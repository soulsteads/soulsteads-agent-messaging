//! Configure and optionally run one standalone, loopback-only private Workspace.
use super::{
    browser_launch, issue_access_key, validate_private_ancestry, validate_private_directory,
};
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
    io::{BufRead, BufReader, IsTerminal, Read, Write},
    net::{Ipv4Addr, TcpListener},
    os::fd::AsRawFd,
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
const BACKENDS: [Backend; 6] = [
    Backend::Codex,
    Backend::Claude,
    Backend::Opencode,
    Backend::Pi,
    Backend::Copilot,
    Backend::Soulsteads,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum Backend {
    Codex,
    Claude,
    Opencode,
    Pi,
    Copilot,
    Soulsteads,
}

impl Backend {
    fn executable(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Opencode => "opencode",
            Self::Pi => "pi",
            Self::Copilot => "copilot",
            Self::Soulsteads => "soulsteads-harness",
        }
    }

    fn name(self) -> &'static str {
        if self == Self::Soulsteads {
            "soulsteads"
        } else {
            self.executable()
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
    pub harness_config: Option<PathBuf>,
    pub harness_home: Option<PathBuf>,
    pub port: Option<u16>,
    pub agent_directory: Option<PathBuf>,
    pub setup_only: bool,
    pub complete: bool,
    pub mode: Mode,
    pub no_browser: bool,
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

fn available_backends() -> Vec<(Backend, PathBuf)> {
    let path = env::var_os("PATH").unwrap_or_default();
    BACKENDS
        .into_iter()
        .filter_map(|backend| Some((backend, find_on_path(backend.executable(), &path)?)))
        .collect()
}

fn select_backend(requested: Option<Backend>, available: Vec<(Backend, PathBuf)>) -> Result<(Backend, PathBuf)> {
    if let Some(backend) = requested {
        return available
            .into_iter()
            .find(|(candidate, _)| *candidate == backend)
            .with_context(|| {
                if backend == Backend::Soulsteads {
                    "Install soulsteads-harness and prepare its provider configuration first.".to_owned()
                } else {
                    format!("Install and sign in to {} first.", backend.executable())
                }
            });
    }
    match available.as_slice() {
        [] => bail!("Install Codex, Claude Code, OpenCode, Pi, Copilot or Soulsteads Agent Harness first."),
        [one] => return Ok(one.clone()),
        _ => {}
    }
    let names = available
        .iter()
        .map(|(backend, _)| backend.name())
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
        .find(|(backend, _)| backend.name() == answer.trim())
        .context("Choose an installed backend with --backend.")
}

fn terminal() -> std::io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
}

// A streamed installer has non-terminal stdin. Require a private
// foreground controlling terminal and at least one interactive stdio
// stream, never print a setup code to piped stdout/stderr or logs.
fn enrollment_terminal() -> Option<fs::File> {
    if !(std::io::stdin().is_terminal()
        || std::io::stdout().is_terminal()
        || std::io::stderr().is_terminal())
    {
        return None;
    }
    let tty = terminal().ok()?;
    // SAFETY: tcgetpgrp receives a live terminal descriptor; getpgrp has
    // no preconditions. Detached/background setup cannot mint a code.
    (tty.is_terminal() && unsafe { libc::tcgetpgrp(tty.as_raw_fd()) == libc::getpgrp() })
        .then_some(tty)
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

// The Harness config is selected by the user, not generated from guessed model
// credentials or copied into the agent's writable project. We only inspect the
// explicit workspace and named provider variables needed to build the ACP
// manifest. Native Harness still owns config validation and provider execution.
fn harness_acp(
    config: Option<&Path>,
    home: Option<&Path>,
    executable: &Path,
    messaging_root: &Path,
    require_environment: bool,
) -> Result<(Value, Vec<String>)> {
    let config = config.context(
        "For --backend soulsteads, supply --harness-config with your reviewed Harness TOML.",
    )?;
    let home = home.context(
        "For --backend soulsteads, supply --harness-home with an existing private Harness state directory.",
    )?;
    for (path, label) in [(config, "Harness config"), (home, "Harness home")] {
        ensure!(
            path.is_absolute() && path.canonicalize().ok().as_deref() == Some(path),
            "{label} must be an existing absolute canonical path without symlinks."
        );
        validate_private_ancestry(path)?;
    }
    validate_private_directory(home)?;
    // SAFETY: geteuid has no preconditions and does not change process state.
    let uid = unsafe { libc::geteuid() };
    let meta = fs::symlink_metadata(config)?;
    ensure!(
        meta.is_file() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "Harness config must be a private regular file owned by you (mode 0600 or stricter)."
    );
    const MAX_CONFIG: u64 = 1024 * 1024;
    let mut raw = String::new();
    fs::File::open(config)?
        .take(MAX_CONFIG + 1)
        .read_to_string(&mut raw)
        .context("Harness config must be readable UTF-8 TOML.")?;
    ensure!(raw.len() as u64 <= MAX_CONFIG, "Harness config exceeds 1 MiB.");
    // TOML parse errors can include input fragments (for example secrets).
    // Never print those fragments in setup diagnostics.
    let document: toml::Value = toml::from_str(&raw)
        .map_err(|_| anyhow::anyhow!("Harness config must be valid TOML."))?;
    let workspace = PathBuf::from(
        document
            .get("grants")
            .and_then(|grants| grants.get("workspace"))
            .and_then(toml::Value::as_str)
            .context("Set the existing absolute grants.workspace in the Harness config.")?,
    );
    ensure!(
        workspace.is_absolute()
            && workspace.canonicalize().ok().as_deref() == Some(workspace.as_path()),
        "Harness grants.workspace must name an existing canonical directory."
    );
    let workspace_meta = fs::symlink_metadata(&workspace)?;
    ensure!(
        workspace_meta.is_dir()
            && workspace_meta.uid() == uid
            && workspace_meta.mode() & 0o022 == 0,
        "Harness workspace must be an owned directory without group or world write access."
    );
    validate_private_ancestry(&workspace)?;
    validate_private_ancestry(executable)?;
    let exe_meta = fs::symlink_metadata(executable)?;
    ensure!(
        exe_meta.is_file()
            && (exe_meta.uid() == uid || exe_meta.uid() == 0)
            && exe_meta.mode() & 0o022 == 0,
        "Harness executable must be controlled by you or root."
    );
    ensure!(
        [config, home, executable, messaging_root]
            .iter()
            .all(|path| !path.starts_with(&workspace))
            && !workspace.starts_with(messaging_root),
        "Keep the Harness executable, config, state and Messaging directory outside the Harness workspace."
    );
    ensure!(
        !home.starts_with(messaging_root) && !messaging_root.starts_with(home),
        "Use separate Harness and Messaging state directories."
    );
    let provider = document
        .get("provider")
        .and_then(toml::Value::as_table)
        .context("Set the provider and model in your Harness config first.")?;
    ensure!(
        provider.get("model").and_then(toml::Value::as_str).is_some_and(|name| !name.trim().is_empty()),
        "Set the provider model in your Harness config."
    );
    ensure!(
        provider.get("base_url").and_then(toml::Value::as_str).is_some_and(|url| !url.trim().is_empty())
            || provider.get("base_url_env").and_then(toml::Value::as_str).is_some_and(|name| !name.is_empty()),
        "Set provider.base_url or provider.base_url_env in your Harness config."
    );
    let mut variables = Vec::new();
    let mut values = serde_json::Map::new();
    for field in ["base_url_env", "api_key_env"] {
        if let Some(entry) = provider.get(field) {
            let name = entry
                .as_str()
                .context("Harness provider environment variable names must be strings.")?;
            let mut bytes = name.bytes();
            ensure!(
                name.len() <= 128
                    && bytes.next().is_some_and(|c| c.is_ascii_uppercase() || c == b'_')
                    && bytes.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_'),
                "Use an uppercase provider environment variable name (letters, digits, underscores)."
            );
            if require_environment {
                ensure!(
                    env::var(name).is_ok_and(|value| !value.is_empty()),
                    "Set the named Harness provider variable {name} in this setup environment."
                );
            }
            // Store variable references only, never copy credential values.
            values.insert(name.to_owned(), json!(format!("{{env:{name}}}")));
            if !variables.iter().any(|variable| variable == name) {
                variables.push(name.to_owned());
            }
        }
    }
    for path in [config, home, executable, workspace.as_path()] {
        ensure!(path.to_str().is_some(), "Harness setup requires UTF-8 paths.");
    }
    Ok((
        json!({
            "defaultBackend": "soulsteads",
            "backends": {
                "soulsteads": {
                    "command": executable,
                    "args": ["--config", config.to_str().unwrap(), "--home", home.to_str().unwrap(), "acp"],
                    "agentHome": workspace,
                    "env": values
                }
            }
        }),
        variables,
    ))
}

// Validate the explicitly requested directory before creating a setup root.
fn reviewed_choices(root: &Path, project: &Path) -> Result<Value> {
    ensure!(
        project.is_absolute() && project.canonicalize()? == project
            && project != root.join("files"),
        "Choose a separate existing absolute canonical agent directory without symlinks"
    );
    validate_private_ancestry(project)?;
    // SAFETY: geteuid has no preconditions and does not change process state.
    let metadata = fs::symlink_metadata(project)?;
    ensure!(
        metadata.is_dir() && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o022 == 0,
        "The selected agent directory must be owned by the setup user and not group/world writable"
    );
    let choices = json!({"files":{"path":root.join("files")},"project":{"path":project}});
    let catalog: super::directory_choices::Choices = serde_json::from_value(choices.clone())?;
    ensure!(
        super::directory_choices::valid_choices(&catalog,[&root.join("state"),&root.join("workspace")])
            && catalog.get("project").is_some_and(|choice| choice.inspect().is_ok_and(|(_, usable)| usable)),
        "Choose an ordinary, safe working directory separate from Messaging state; linked profiles require explicit host enrollment"
    );
    Ok(choices)
}

pub(super) fn manifest(root: &Path, acp: Option<Value>, port: u16, agent_directory: Option<&Path>) -> Result<Value> {
    let state = root.join("state");
    let workspace = root.join("workspace");
    let Some(acp) = acp else {
        return Ok(json!({
            "stateDir": state, "agents": [],
            "privateWorkspace": {
                "directory": workspace, "owner": "local-owner",
                "origin": format!("http://127.0.0.1:{port}"), "browserLogin": true,
                "configurationEditor": true, "setupOnly": true, "agents": []
            }
        }));
    };
    let mut agent = json!({"acp": acp});
    for connector in ["telegram", "discord", "slack", "matrix", "mattermost", "whatsapp", "web"] {
        agent[connector] = json!({"enabled": false});
    }
    let mut expected = json!({
        "stateDir": state, "agents": [{"id": "local", "config": agent}],
        "privateWorkspace": {
            "directory": workspace, "owner": "local-owner",
            "origin": format!("http://127.0.0.1:{port}"), "browserLogin": true,
            "connectorCredentialSetup": {"local":["telegram","slack","discord","matrix","mattermost"]},
            "agents": ["local"]
        }
    });
    if let Some(project) = agent_directory {
        let choices = reviewed_choices(root, project)?;
        let catalog: super::directory_choices::Choices = serde_json::from_value(choices.clone())?;
        ensure!(
            catalog.values().all(|choice| choice.inspect().is_ok_and(|(_, usable)| usable)),
            "Choose ordinary, safe working directories; linked profiles require explicit host enrollment"
        );
        expected["privateWorkspace"]["directoryChoices"] = json!({"local":choices});
    }
    Ok(expected)
}

fn prepare(root: &Path, acp: Option<Value>, port: u16, mode: Mode, agent_directory: Option<&Path>) -> Result<bool> {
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
        if fresh {
            validate_private_directory(dir)?;
        } else {
            // An existing root is only admitted as a complete setup. In
            // particular a user's pre-created project or empty directory must
            // not be initialized implicitly or produce a raw ENOENT error.
            validate_private_directory(dir).context(
                "Existing Workspace setup is incomplete or unsafe; choose a new nonexistent --directory (Workspace state root, not a project directory). Existing state was not changed.",
            )?;
        }
    }
    let setup_only = acp.is_none();
    let expected = manifest(root, acp, port, agent_directory)?;
    if let Some(disk) = disk {
        disk.write(&serde_json::to_vec_pretty(&expected)?, true)?;
        let key = issue_access_key(&workspace, false)?;
        disk.write_private(KEY_FILE, format!("{key}\n").as_bytes(), true)?;
        if setup_only {
            println!("A separate private Workspace key is saved at {}; it cannot sign in to setup-only mode. Use the one-time owner enrollment code.", root.join(KEY_FILE).display());
        } else {
            println!(
                "Save the Workspace key from {} and then remove that file.",
                root.join(KEY_FILE).display()
            );
        }
    } else {
        let previous = Disk::read_snapshot(root, MANIFEST, 32 * 1024)?.context(
            "Existing Workspace setup is incomplete; choose a new nonexistent --directory (Workspace state root, not a project directory). Existing state was not changed.",
        )?;
        let previous: Value = serde_json::from_slice(&previous)?;
        let mut older = expected.clone();
        if let Some(settings) = older["privateWorkspace"].as_object_mut() {
            settings.remove("connectorCredentialSetup");
        }
        ensure!(
            previous == expected || previous == older,
            "Existing Workspace settings differ. Use the same options or a new directory."
        );
        super::login::check_verifier_metadata(&workspace)?;
    }
    Ok(fresh)
}

// Promotion is a new host-only, stopped operation, not a migration or
// implicit edit of a configured installation. Retain the existing owner
// verifier and journal, and never start an agent as part of promotion.
fn complete(root: &Path, acp: Value, port: u16, agent_directory: Option<&Path>) -> Result<()> {
    let state = root.join("state");
    let workspace = root.join("workspace");
    for directory in [root, &state, &state.join("local"), &workspace, &root.join("files")] {
        validate_private_directory(directory)?;
    }
    // Gateway startup obtains the state lock before the manifest and Workspace
    // locks. Follow that same order; all three must exclude live services.
    let state_guard = Disk::open(&state, "sessions.json", 1)?;
    let disk = Disk::open(root, MANIFEST, 32 * 1024)?;
    let owner_guard = Disk::open(&workspace, super::login::VERIFIER_FILE, super::login::VERIFIER_LIMIT)?;
    super::login::check_verifier_metadata(&workspace)?;
    ensure!(
        super::owner::read(&owner_guard)?.is_some(),
        "Issue a first-owner enrollment code before completing setup"
    );
    let previous = disk.read()?.context("Missing setup-only manifest")?;
    ensure!(
        serde_json::from_slice::<Value>(&previous)? == manifest(root, None, port, None)?,
        "Expected the unchanged setup-only manifest created by this setup command. No settings were overwritten."
    );
    let candidate = manifest(root, Some(acp), port, agent_directory)?;
    // Apply the same gateway validation used at startup without creating a
    // Bridge, launching a process, probing a provider, or binding a listener.
    crate::gateway::Gateway::load(candidate.clone(), &env::vars().collect())?;
    state_guard.rebind()?;
    owner_guard.rebind()?;
    ensure!(disk.read()?.as_deref() == Some(previous.as_slice()), "Setup-only manifest changed");
    let bytes = serde_json::to_vec_pretty(&candidate)?;
    let write = disk.write(&bytes, false);
    disk.confirm_pending_publication()?;
    if disk.read()?.as_deref() == Some(bytes.as_slice()) { return Ok(()); }
    write?;
    bail!("Setup completion publication could not be confirmed")
}

/// Host-only stopped completion using the same generated native model profile
/// as the first-owner browser. No command, key, or endpoint is accepted from
/// CLI text; the host explicitly supplies HARNESS_BASE_URL and optionally
/// HARNESS_API_KEY in its launch environment. Never start or probe an agent.
pub fn complete_generated_harness(
    root:&Path,port:Option<u16>,protocol:&str,model:&str,use_host_key:bool,
    environment:std::collections::BTreeMap<String,String>,
)->Result<()> {
    let state=root.join("state");let workspace=root.join("workspace");
    for directory in [root,&state,&state.join("local"),&workspace,&root.join("files")] {validate_private_directory(directory)?;}
    let state_guard=Disk::open(&state,"sessions.json",1)?;
    let disk=Disk::open(root,MANIFEST,32*1024)?;
    let owner_guard=Disk::open(&workspace,super::login::VERIFIER_FILE,super::login::VERIFIER_LIMIT)?;
    super::login::check_verifier_metadata(&workspace)?;
    ensure!(super::owner::read(&owner_guard)?.is_some(),"Issue a first-owner enrollment code before completing setup");
    let previous=disk.read()?.context("Missing setup-only manifest")?;
    let raw:Value=serde_json::from_slice(&previous).map_err(|_|anyhow::anyhow!("Invalid setup-only manifest"))?;
    // The saved setup-only template, not a new CLI default, defines the port.
    // The complete_host_harness helper checks the exact entire template under
    // these same stopped state, manifest and owner locks.
    let saved_port=raw["privateWorkspace"]["origin"].as_str()
        .and_then(|origin|url::Url::parse(origin).ok())
        .and_then(|origin|origin.port_or_known_default())
        .filter(|port|*port>=1024).context("Invalid saved setup-only port")?;
    ensure!(port.is_none_or(|port|port==saved_port),"Explicit port does not match the saved setup-only Workspace");
    let completion=super::setup_web::complete_host_harness(root,saved_port,&raw,protocol,model,use_host_key,&environment)?;
    state_guard.rebind()?;owner_guard.rebind()?;
    ensure!(disk.read()?.as_deref()==Some(previous.as_slice()),"Setup-only manifest changed");
    let bytes=serde_json::to_vec_pretty(&completion.manifest)?;
    if let Some(generated)=completion.generated {let _=generated.keep();}
    let write=disk.write(&bytes,false);
    disk.confirm_pending_publication()?;
    if disk.read()?.as_deref()==Some(bytes.as_slice()){return Ok(());}
    write?;bail!("Setup completion publication could not be confirmed")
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
fn check_manager(backend: Backend, shell: &Path, variables: &[String]) -> Result<()> {
    let environment = manager(&["show-environment"])?;
    for name in variables {
        ensure!(
            environment.lines().any(|line| line.split_once('=').is_some_and(|(key, value)| key == name.as_str() && !value.is_empty())),
            "The user manager is missing Harness provider variable {name}. Use --foreground or configure the user service environment privately."
        );
    }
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
                .is_ok_and(|text| browser_launch::recognized_login_page(&text))
        {
            manager(&["is-active", "--quiet", UNIT])?;
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!("Workspace did not become ready. Check systemctl --user status {UNIT}.");
}

fn print_setup_only_instructions(root: &Path, port: u16) {
    println!("Prepared setup-only Workspace at http://127.0.0.1:{port}/; no backend, connector or listener started.");
    println!("Issue a one-time owner code with workspace issue-enrollment --directory {} in a private terminal before starting.", root.join("workspace").display());
    println!("Start with --serve --config {}.", root.join(MANIFEST).display());
    println!("Install and review a backend, stop Messaging, then use workspace setup --prepare --complete --backend BACKEND to connect it.");
}

/// Fresh, backend-less setup has the exact same zero-agent manifest as the
/// explicit offline setup-only command. Only an interactive private terminal
/// may issue a first owner code and start the requested existing local mode.
async fn first_empty_setup(root: &Path, port: u16, request: &Request) -> Result<()> {
    let mut tty = (request.mode != Mode::Prepare).then(enrollment_terminal).flatten();
    let mode = if tty.is_some() { request.mode } else { Mode::Prepare };
    if mode == Mode::Service {
        #[cfg(target_os = "linux")]
        {
            // Same user-manager availability check as ordinary first setup,
            // with no backend PATH or provider credential to admit.
            manager(&["show-environment"])?;
        }
        #[cfg(not(target_os = "linux"))]
        bail!("Use --foreground or --prepare on this platform.");
    }
    let fresh = prepare(root, None, port, mode, None)?;
    let exe = env::current_exe()?;
    let manifest = root.join(MANIFEST);
    validate(&exe, root, &manifest)?;
    if !fresh || mode == Mode::Prepare {
        print_setup_only_instructions(root, port);
        return Ok(());
    }
    let tty = tty.as_mut().context("A private terminal is required to issue an owner code")?;
    // Acquire the owner record lock and require that it is still absent.
    // Neither an existing account nor someone else's pending code is replaced.
    let code = super::owner::issue_first_enrollment(&root.join("workspace"))?;
    writeln!(tty, "One-time enrollment code (valid for 30 minutes): {code}")
        .and_then(|_| tty.flush())
        .context("Could not deliver the owner code privately. Nothing started; explicitly issue a replacement while stopped.")?;
    drop(code);
    println!("No backend is installed yet. Complete first-owner enrollment, then the private setup screen explains how to connect a reviewed backend.");
    let open_browser = browser_launch::requested(request.no_browser);
    let url = format!("http://127.0.0.1:{port}/");
    match mode {
        Mode::Prepare => unreachable!("handled without issuing a code"),
        Mode::Foreground => {
            println!("Workspace: {url} (stop with Ctrl-C)");
            let mut serve = command(&exe, root);
            serve.arg("--serve").arg("--config").arg(&manifest);
            serve.env_remove(browser_launch::FOREGROUND_PORT);
            if open_browser {
                serve.env(browser_launch::FOREGROUND_PORT, port.to_string());
            }
            return Err(serve.exec().into());
        }
        Mode::Service => {
            #[cfg(target_os = "linux")]
            {
                serve_unit(&exe, root, &manifest, port).await?;
                println!("Workspace: {url}\nStop: systemctl --user stop {UNIT}");
                if open_browser {
                    browser_launch::launch(port);
                }
            }
        }
    }
    Ok(())
}

struct ExistingSetup {
    raw: Value,
    port: u16,
    backend: Option<Backend>,
}

/// Admit only a previously prepared standalone root. Do not infer or
/// overwrite an arbitrary pre-existing directory or a custom multi-agent
/// manifest. The saved configuration remains the source of truth on repeat.
fn existing_setup(root: &Path) -> Result<Option<ExistingSetup>> {
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
        Ok(_) => {}
    }
    let state = root.join("state");
    let workspace = root.join("workspace");
    for path in [
        root,
        &state,
        &state.join("local"),
        &workspace,
        &root.join("files"),
    ] {
        validate_private_directory(path).context(
            "Existing Workspace setup is incomplete or unsafe; choose a new nonexistent --directory (Workspace state root, not a project directory). Existing state was not changed.",
        )?;
    }
    let bytes = Disk::read_snapshot(root, MANIFEST, 1024 * 1024)?.context(
        "Existing Workspace setup is incomplete or unsafe; choose a new nonexistent --directory. Existing state was not changed.",
    )?;
    let raw = crate::settings::parse_object(std::str::from_utf8(&bytes)?).map_err(|_| {
        anyhow::anyhow!(
            "Existing Workspace settings differ or are invalid; nothing was overwritten."
        )
    })?;
    let ws = &raw["privateWorkspace"];
    ensure!(
        raw["stateDir"] == json!(state)
            && ws["directory"] == json!(workspace)
            && ws["owner"] == "local-owner"
            && ws["browserLogin"] == true,
        "Existing Workspace settings differ. Use a standalone setup root or start the reviewed manifest directly."
    );
    let origin = ws["origin"]
        .as_str()
        .context("Existing Workspace has no saved origin")?;
    let port = origin
        .strip_prefix("http://127.0.0.1:")
        .and_then(|port| port.parse::<u16>().ok())
        .filter(|port| *port >= 1024)
        .context("Existing Workspace settings differ: expected a direct loopback port")?;
    ensure!(
        origin == format!("http://127.0.0.1:{port}"),
        "Existing Workspace settings differ: expected a canonical loopback origin"
    );
    let backend = if ws["setupOnly"] == true {
        ensure!(
            raw["agents"] == json!([]) && ws["agents"] == json!([]),
            "Existing Workspace settings differ: setup-only must have no agents"
        );
        None
    } else {
        let agents = raw["agents"].as_array().context("Missing saved agents")?;
        ensure!(
            agents.len() == 1 && agents[0]["id"] == "local" && ws["agents"] == json!(["local"]),
            "Existing Workspace settings differ. Use a standalone setup root or start the reviewed manifest directly."
        );
        let selected = agents[0]["config"]["acp"]["defaultBackend"]
            .as_str()
            .context("Existing Workspace has no saved selected backend")?;
        Some(
            BACKENDS
                .iter()
                .copied()
                .find(|backend| backend.name() == selected)
                .context("Existing Workspace settings differ: unsupported saved backend")?,
        )
    };
    super::login::check_verifier_metadata(&workspace)?;
    Ok(Some(ExistingSetup { raw, port, backend }))
}

fn resume_acp(
    saved: &ExistingSetup,
    request: &Request,
    backend: Backend,
    executable: &Path,
    root: &Path,
) -> Result<(Value, Vec<String>)> {
    ensure!(
        request.backend.is_none_or(|requested| requested == backend),
        "Existing Workspace settings differ. Use the saved backend or workspace configure backend before starting."
    );
    let config = &saved.raw["agents"][0]["config"];
    let acp = config["acp"].clone();
    if let Some(directory) = request.agent_directory.as_ref() {
        ensure!(
            saved.raw["privateWorkspace"]["directoryChoices"]["local"]
                .as_object()
                .is_some_and(|choices| choices
                    .values()
                    .any(|choice| choice["path"].as_str() == directory.to_str())),
            "Existing Workspace settings differ. Use an enrolled directory or workspace configure directory."
        );
    }
    if backend != Backend::Soulsteads {
        ensure!(
            request.harness_config.is_none() && request.harness_home.is_none(),
            "Existing Workspace settings differ. Harness options require the saved native Harness backend."
        );
        return Ok((acp, Vec::new()));
    }
    ensure!(
        request.agent_directory.is_none(),
        "Native Harness uses the reviewed grants.workspace from its own configuration"
    );
    let profile = &acp["backends"]["soulsteads"];
    let args = profile["args"]
        .as_array()
        .context("Existing Workspace settings differ: invalid native Harness launch")?;
    ensure!(
        profile["command"].as_str() == executable.to_str()
            && args.len() == 5
            && args[0] == "--config"
            && args[2] == "--home"
            && args[4] == "acp"
            && args[1].as_str().is_some()
            && args[3].as_str().is_some()
            && request
                .harness_config
                .as_ref()
                .is_none_or(|path| args[1].as_str() == path.to_str())
            && request
                .harness_home
                .as_ref()
                .is_none_or(|path| args[3].as_str() == path.to_str()),
        "Existing Workspace settings differ. Use the saved reviewed Harness executable, config and home."
    );
    // Re-admit the actual reviewed config, state, executable and grants
    // workspace with the same path checks as the fresh setup. Environment
    // sources come from the retained profile, not reconstructed defaults.
    let (validated, _) = harness_acp(
        args[1].as_str().map(Path::new),
        args[3].as_str().map(Path::new),
        executable,
        root,
        false,
    )?;
    let approved = &validated["backends"]["soulsteads"];
    ensure!(
        profile["command"] == approved["command"]
            && profile["args"] == approved["args"]
            && profile["agentHome"] == approved["agentHome"],
        "Existing Workspace settings differ. Restore the reviewed Harness working directory and launch."
    );
    for name in approved["env"]
        .as_object()
        .into_iter()
        .flat_map(|object| object.keys())
    {
        ensure!(
            profile["env"][name]
                .as_str()
                .is_some_and(|value| !value.is_empty()),
            "Existing Workspace is missing an explicit reviewed Harness provider environment binding"
        );
    }
    // Reuse exactly the saved launch environment, including literal enrolled
    // preset endpoints. Only unresolved explicit references need the manager
    // environment; do not reconstruct or overwrite the profile from defaults.
    let mut variables = Vec::new();
    for name in profile["env"]
        .as_object()
        .into_iter()
        .flat_map(|object| object.values())
        .filter_map(Value::as_str)
        .filter_map(|value| value.strip_prefix("{env:")?.strip_suffix('}'))
    {
        let mut bytes = name.bytes();
        ensure!(
            name.len() <= 128
                && bytes
                    .next()
                    .is_some_and(|c| c.is_ascii_uppercase() || c == b'_')
                && bytes.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_'),
            "Existing Workspace has an invalid saved Harness variable reference"
        );
        ensure!(
            env::var(name).is_ok_and(|value| !value.is_empty()),
            "Set the named saved Harness provider variable {name} in this setup environment."
        );
        if !variables.iter().any(|variable| variable == name) {
            variables.push(name.to_owned());
        }
    }
    Ok((acp, variables))
}

pub async fn run(request: Request) -> Result<()> {
    // SAFETY: geteuid has no preconditions and does not change process state.
    ensure!(
        unsafe { libc::geteuid() } != 0,
        "Run setup as your normal user, not root."
    );
    let mode = request.mode;
    let root = match request.directory.as_ref() {
        Some(path) => path.clone(),
        None => {
            let home = PathBuf::from(env::var_os("HOME").context("HOME is not set.")?);
            ensure!(home.is_absolute() && home.canonicalize()? == home,
                "HOME must be a canonical absolute directory.");
            let suite = home.join(".soulsteads");
            validate_private_ancestry(&suite)?;
            mkdir_private(&suite)?;
            validate_private_directory(&suite)?;
            let product = suite.join("messaging");
            mkdir_private(&product)?;
            validate_private_directory(&product)?;
            product.join("workspace")
        }
    };
    let existing = existing_setup(&root)?;
    if let (Some(saved), Some(requested)) = (existing.as_ref(), request.port) {
        ensure!(requested == saved.port,
            "Existing Workspace settings differ. Use the saved loopback port or choose a new directory.");
    }
    let port = request.port.or_else(|| existing.as_ref().map(|saved| saved.port)).unwrap_or(8787);
    ensure!(port >= 1024, "Choose a port from 1024 to 65535.");
    if request.setup_only {
        ensure!(
            mode == Mode::Prepare && !request.complete && request.backend.is_none()
                && request.harness_config.is_none() && request.harness_home.is_none() && request.agent_directory.is_none(),
            "--setup-only requires --prepare and no backend options"
        );
        prepare(&root, None, port, mode, None)?;
        validate(&env::current_exe()?, &root, &root.join(MANIFEST))?;
        print_setup_only_instructions(&root, port);
        return Ok(());
    }
    ensure!(!request.complete || (mode == Mode::Prepare && request.backend.is_some()),
        "--complete requires --prepare and an explicit --backend");
    if let Some(directory) = request.agent_directory.as_deref() {
        reviewed_choices(&root, directory)?;
    }
    let mut available = available_backends();
    if existing.is_none()
        && !request.complete
        && request.backend.is_none()
        && request.harness_config.is_none()
        && request.harness_home.is_none()
    {
        // A bare Harness executable is not an implicit ready-to-launch
        // backend: native Harness requires expressly reviewed config and
        // state paths. Never guess or read a user's provider config here.
        available.retain(|(backend, _)| *backend != Backend::Soulsteads);
    }
    if existing.is_none() && !request.complete && request.backend.is_none() && available.is_empty() {
        ensure!(
            request.harness_config.is_none() && request.harness_home.is_none() && request.agent_directory.is_none(),
            "No backend is installed. Prepare setup-only without backend options, then install and explicitly complete with your reviewed backend and working directory."
        );
        return first_empty_setup(&root, port, &request).await;
    }
    let resumed = existing.as_ref().filter(|_| !request.complete);
    let saved_backend = resumed.map(|saved| saved.backend.with_context(|| format!(
        "Existing Workspace is setup-only; its owner state was not changed. Start the saved manifest with --serve --config {} after obtaining the owner code. Stop Messaging before using workspace setup --prepare --complete --backend BACKEND.",
        root.join(MANIFEST).display()
    ))).transpose()?;
    if let (Some(saved), Some(requested)) = (saved_backend, request.backend) {
        ensure!(saved == requested,
            "Existing Workspace settings differ. Use the saved backend or workspace configure backend before starting.");
    }
    let (backend, executable) = select_backend(saved_backend.or(request.backend), available)?;
    let (acp, variables) = if let Some(saved) = resumed {
        resume_acp(saved, &request, backend, &executable, &root)?
    } else if backend == Backend::Soulsteads {
        ensure!(request.agent_directory.is_none(), "Native Harness uses the reviewed grants.workspace from its own configuration");
        harness_acp(
            request.harness_config.as_deref(),
            request.harness_home.as_deref(),
            &executable,
            &root,
            true,
        )?
    } else {
        ensure!(
            request.harness_config.is_none() && request.harness_home.is_none(),
            "--harness-config and --harness-home require --backend soulsteads."
        );
        (json!({"defaultBackend": backend.name(), "agentHome": root.join("files")}), Vec::new())
    };
    #[cfg(not(target_os = "linux"))]
    let _ = variables;
    if mode == Mode::Service {
        #[cfg(target_os = "linux")]
        check_manager(backend, &executable, &variables)?;
        #[cfg(not(target_os = "linux"))]
        bail!("Use --foreground or --prepare on this platform.");
    }
    if request.complete {
        complete(&root, acp, port, request.agent_directory.as_deref())?;
        validate(&env::current_exe()?, &root, &root.join(MANIFEST))?;
        println!("Saved the reviewed backend. Owner state retained. Start Messaging with --serve --config {}.", root.join(MANIFEST).display());
        return Ok(());
    }
    let exe = env::current_exe()?;
    let manifest = root.join(MANIFEST);
    let fresh = if resumed.is_some() {
        // Preserve saved bytes and credentials. Prepare/foreground validate
        // the actual saved manifest below; serve_unit validates stopped/new
        // services and verifies an already-active exact unit without opening
        // the live gateway's locked agent state.
        false
    } else {
        prepare(&root, Some(acp), port, mode, request.agent_directory.as_deref())?
    };
    let open_browser = fresh && browser_launch::requested(request.no_browser);
    let url = format!("http://127.0.0.1:{}/", port);
    match mode {
        Mode::Prepare => {
            validate(&exe, &root, &manifest)?;
            println!("Prepared {url}; nothing started.");
        }
        Mode::Foreground => {
            validate(&exe, &root, &manifest)?;
            println!("Workspace: {url} (stop with Ctrl-C)");
            let mut serve = command(&exe, &root);
            serve.arg("--serve").arg("--config").arg(&manifest);
            // Only a fresh interactive graphical setup may ask its own
            // foreground HTTP listener to open once ready.
            serve.env_remove(browser_launch::FOREGROUND_PORT);
            if open_browser {
                serve.env(browser_launch::FOREGROUND_PORT, port.to_string());
            }
            return Err(serve.exec().into());
        }
        Mode::Service => {
            #[cfg(target_os = "linux")]
            {
                serve_unit(&exe, &root, &manifest, port).await?;
                println!("Workspace: {url}\nStop: systemctl --user stop {UNIT}");
                if fresh && let Ok(mut tty) = terminal() {
                    if let Some(key) = Disk::read_snapshot(&root, KEY_FILE, 128)? {
                        let _ = tty
                            .write_all(b"One-time Workspace key: ")
                            .and_then(|_| tty.write_all(&key));
                    }
                }
                if open_browser {
                    browser_launch::launch(port);
                }
            }
        }
    }
    Ok(())
}
