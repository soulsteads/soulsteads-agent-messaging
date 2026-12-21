//! Configure and optionally run one standalone, loopback-only private Workspace.
use super::{issue_access_key, validate_private_ancestry, validate_private_directory};
use crate::private_journal::Disk;
#[cfg(target_os = "linux")]
use crate::service;
use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use serde_json::{Value, json};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const MANIFEST: &str = "workspace.json";
const KEY_FILE: &str = "login-key";
#[cfg(target_os = "linux")]
const UNIT: &str = "soulsteads-messaging.service";
const BACKENDS: [Backend; 4] = [
    Backend::Codex,
    Backend::Claude,
    Backend::Opencode,
    Backend::Pi,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum Backend {
    Codex,
    Claude,
    Opencode,
    Pi,
}

impl Backend {
    fn executable(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Opencode => "opencode",
            Self::Pi => "pi",
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Mode {
    Service,
    Foreground,
    Prepare,
}

pub struct Request {
    pub directory: Option<PathBuf>,
    pub backend: Option<Backend>,
    pub port: u16,
    pub mode: Mode,
}

fn find_on_path(name: &str, path: &std::ffi::OsStr) -> Option<PathBuf> {
    env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find_map(|path| {
            let info = fs::metadata(&path).ok()?;
            (info.is_file() && info.mode() & 0o111 != 0)
                .then(|| path.canonicalize().ok())
                .flatten()
        })
}

fn select_backend(requested: Option<Backend>) -> Result<(Backend, PathBuf)> {
    let path = env::var_os("PATH").unwrap_or_default();
    let available = BACKENDS
        .into_iter()
        .filter_map(|backend| Some((backend, find_on_path(backend.executable(), &path)?)))
        .collect::<Vec<_>>();
    if let Some(backend) = requested {
        return available
            .into_iter()
            .find(|(candidate, _)| *candidate == backend)
            .with_context(|| format!("Install and sign in to {} first.", backend.executable()));
    }
    match available.as_slice() {
        [] => bail!("Install and sign in to Codex, Claude Code, OpenCode or Pi first."),
        [one] => return Ok(one.clone()),
        _ => {}
    }
    let names = available
        .iter()
        .map(|(backend, _)| backend.executable())
        .collect::<Vec<_>>()
        .join(", ");
    let mut tty = terminal()
        .with_context(|| format!("Multiple backends found ({names}); choose --backend."))?;
    write!(tty, "Backend ({names}): ")?;
    tty.flush()?;
    let mut answer = String::new();
    BufReader::new(tty).take(32).read_line(&mut answer)?;
    available
        .into_iter()
        .find(|(backend, _)| backend.executable() == answer.trim())
        .context("Choose an installed backend with --backend.")
}

fn terminal() -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
}

fn mkdir_private(path: &Path) -> Result<bool> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn check_loopback_port(port: u16) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .context("Local Workspace port is unavailable. Choose another port with --port.")?;
    drop(listener);
    Ok(())
}

fn prepare(root: &Path, backend: Backend, port: u16, mode: Mode) -> Result<bool> {
    ensure!(
        root.is_absolute() && root != Path::new("/"),
        "Choose an absolute private directory, not /."
    );
    let parent = root
        .parent()
        .context("Choose a private directory with an existing parent.")?;
    ensure!(
        parent.canonicalize()? == parent,
        "Workspace path must be canonical and contain no symlinks."
    );
    validate_private_ancestry(root)?;
    if mode != Mode::Prepare
        && fs::symlink_metadata(root).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        // A normal first-start conflict must not reserve the Workspace or issue a key.
        // Do not probe an existing Workspace here: its matching service may already be running.
        check_loopback_port(port)?;
    }
    let fresh = mkdir_private(root)?;
    validate_private_directory(root)?;
    // Initial publication is exclusive. A retry only reads the existing
    // manifest, which can be locked for edits by the running Workspace.
    let disk = if fresh {
        Some(Disk::open(root, MANIFEST, 32 * 1024)?)
    } else {
        None
    };
    let state = root.join("state");
    let workspace = root.join("workspace");
    let files = root.join("files");
    for dir in [&state, &state.join("local"), &workspace, &files] {
        if fresh {
            ensure!(
                mkdir_private(dir)?,
                "A setup directory already exists; nothing was overwritten."
            );
        }
        validate_private_directory(dir)?;
    }
    let mut agent = json!({"acp": {"defaultBackend": backend.executable(), "agentHome": files}});
    for connector in [
        "telegram",
        "discord",
        "slack",
        "matrix",
        "mattermost",
        "whatsapp",
        "web",
    ] {
        agent[connector] = json!({"enabled": false});
    }
    let expected = json!({
        "stateDir": state, "agents": [{"id": "local", "config": agent}],
        "privateWorkspace": {
            "directory": workspace, "owner": "local-owner",
            "origin": format!("http://127.0.0.1:{port}"), "browserLogin": true,
            "agents": ["local"]
        }
    });
    if let Some(disk) = disk {
        disk.write(&serde_json::to_vec_pretty(&expected)?, true)?;
        let key = issue_access_key(&workspace, false)?;
        disk.write_private(KEY_FILE, format!("{key}\n").as_bytes(), true)?;
        println!(
            "Save the Workspace key from {} and then remove that file.",
            root.join(KEY_FILE).display()
        );
    } else {
        let previous = Disk::read_snapshot(root, MANIFEST, 32 * 1024)?.context(
            "Setup was incomplete; use a new directory without removing existing state.",
        )?;
        ensure!(
            serde_json::from_slice::<Value>(&previous)? == expected,
            "Existing Workspace settings differ. Use the same options or a new directory."
        );
        super::login::check_verifier_metadata(&workspace)?;
    }
    Ok(fresh)
}

fn command(exe: &Path, root: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.current_dir(root).stdin(Stdio::null());
    cmd
}

fn validate(exe: &Path, root: &Path, manifest: &Path) -> Result<()> {
    ensure!(
        command(exe, root)
            .arg("--check-config")
            .arg("--config")
            .arg(manifest)
            .status()?
            .success(),
        "Workspace configuration check failed."
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn manager(args: &[&str]) -> Result<String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .context("Could not reach systemd; try --foreground.")?;
    ensure!(
        output.status.success(),
        "User service command failed: systemctl --user {}",
        args.join(" ")
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[cfg(target_os = "linux")]
fn check_manager(backend: Backend, shell: &Path) -> Result<()> {
    let environment = manager(&["show-environment"])?;
    let path = environment
        .lines()
        .find_map(|line| line.strip_prefix("PATH="));
    let fallback;
    let path = match path {
        Some(path) => path,
        None => {
            let result = Command::new("systemd-path")
                .arg("search-binaries-default")
                .output()?;
            ensure!(
                result.status.success(),
                "Could not determine the user manager PATH."
            );
            fallback = String::from_utf8(result.stdout)?;
            fallback.trim_end()
        }
    };
    ensure!(
        find_on_path(backend.executable(), path.as_ref()).as_deref() == Some(shell),
        "systemd cannot find the same {} executable. Use --foreground or configure the user manager PATH.",
        backend.executable()
    );
    Ok(())
}

#[cfg(target_os = "linux")]
async fn serve_unit(exe: &Path, root: &Path, manifest: &Path, port: u16) -> Result<()> {
    let unit = service::user_destination()?;
    let install = |dry_run| {
        service::install_in(
            service::InstallRequest {
                scope: service::Scope::User,
                run_as: None,
                dry_run,
                config: manifest.into(),
            },
            root,
        )
    };
    let expected = install(true)?;
    let mut checked = false;
    match fs::symlink_metadata(&unit) {
        Ok(meta) => ensure!(
            meta.is_file() && fs::read_to_string(&unit)? == expected,
            "Existing Messaging user unit differs and was not replaced or started."
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let fragment =
                manager(&["show", UNIT, "--property=FragmentPath", "--value"]).unwrap_or_default();
            ensure!(
                fragment.trim().is_empty(),
                "A different Messaging user unit already exists."
            );
            check_loopback_port(port)?;
            validate(exe, root, manifest)?;
            checked = true;
            println!("{}", install(false)?);
        }
        Err(e) => return Err(e.into()),
    }
    manager(&["daemon-reload"])?;
    let fragment = manager(&["show", UNIT, "--property=FragmentPath", "--value"])?;
    let dropins = manager(&["show", UNIT, "--property=DropInPaths", "--value"])?;
    ensure!(
        Path::new(fragment.trim()).canonicalize()? == unit.canonicalize()?
            && dropins.trim().is_empty(),
        "Unexpected systemd unit path or drop-ins; did not start."
    );
    if manager(&["is-active", "--quiet", UNIT]).is_err() {
        if !checked {
            validate(exe, root, manifest)?;
        }
        // Check the ordinary startup conflict separately from service readiness.
        check_loopback_port(port)?;
        manager(&["start", UNIT])?;
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(1))
        .build()?;
    let url = format!("http://127.0.0.1:{port}/login");
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Ok(response) = client.get(&url).send().await
            && response.status().is_success()
            && response
                .text()
                .await
                .is_ok_and(|text| text.contains("Workspace access key"))
        {
            manager(&["is-active", "--quiet", UNIT])?;
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!("Workspace did not become ready. Check systemctl --user status {UNIT}.");
}

pub async fn run(request: Request) -> Result<()> {
    // SAFETY: geteuid has no preconditions and does not change process state.
    ensure!(
        unsafe { libc::geteuid() } != 0,
        "Run setup as your normal user, not root."
    );
    ensure!(request.port >= 1024, "Choose a port from 1024 to 65535.");
    let mode = request.mode;
    let root = match request.directory {
        Some(path) => path,
        None => PathBuf::from(env::var_os("HOME").context("HOME is not set.")?)
            .join(".soulsteads-messaging-local"),
    };
    let (backend, executable) = select_backend(request.backend)?;
    #[cfg(not(target_os = "linux"))]
    let _ = executable;
    if mode == Mode::Service {
        #[cfg(target_os = "linux")]
        check_manager(backend, &executable)?;
        #[cfg(not(target_os = "linux"))]
        bail!("Use --foreground or --prepare on this platform.");
    }
    let fresh = prepare(&root, backend, request.port, mode)?;
    #[cfg(not(target_os = "linux"))]
    let _ = fresh;
    let exe = env::current_exe()?;
    let manifest = root.join(MANIFEST);
    let url = format!("http://127.0.0.1:{}/", request.port);
    match mode {
        Mode::Prepare => {
            validate(&exe, &root, &manifest)?;
            println!("Prepared {url}; nothing started.");
        }
        Mode::Foreground => {
            validate(&exe, &root, &manifest)?;
            println!("Workspace: {url} (stop with Ctrl-C)");
            return Err(command(&exe, &root)
                .arg("--serve")
                .arg("--config")
                .arg(&manifest)
                .exec()
                .into());
        }
        Mode::Service => {
            #[cfg(target_os = "linux")]
            {
                serve_unit(&exe, &root, &manifest, request.port).await?;
                println!("Workspace: {url}\nStop: systemctl --user stop {UNIT}");
                if fresh && let Ok(mut tty) = terminal() {
                    let disk = Disk::open(&root, MANIFEST, 32 * 1024)?;
                    if let Some(key) = disk.read_private(KEY_FILE, 128)? {
                        let _ = tty
                            .write_all(b"One-time Workspace key: ")
                            .and_then(|_| tty.write_all(&key));
                    }
                }
            }
        }
    }
    Ok(())
}
