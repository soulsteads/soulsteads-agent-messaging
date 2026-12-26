//! Best-effort, one-time handoff to the local desktop after real readiness.
//! A browser invocation is not a service prerequisite.
use std::{
    env, fs,
    io::IsTerminal,
    net::{Ipv4Addr, SocketAddr},
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

// This private handoff contains only the checked loopback port. It survives
// the foreground setup exec, not service installation or agent environments.
pub(super) const FOREGROUND_PORT: &str = "SOULSTEADS_MESSAGING_ONBOARDING_PORT";

fn present(name: &str) -> bool {
    env::var_os(name).is_some_and(|value| !value.is_empty())
}

fn local_desktop() -> bool {
    if env::var_os("SOULSTEADS_NO_BROWSER").is_some_and(|value| value == "1")
        || ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
            .iter()
            .any(|name| present(name))
    {
        return false;
    }
    #[cfg(target_os = "linux")]
    let graphical = present("DISPLAY") || present("WAYLAND_DISPLAY");
    #[cfg(target_os = "macos")]
    let graphical = present("TERM_PROGRAM");
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let graphical = false;
    if !graphical {
        return false;
    }
    let Ok(terminal) = fs::OpenOptions::new().read(true).open("/dev/tty") else {
        return false;
    };
    // SAFETY: tcgetpgrp receives a live terminal descriptor; getpgrp has no
    // preconditions. A background job or detached/SSH process may not launch.
    terminal.is_terminal() && unsafe { libc::tcgetpgrp(terminal.as_raw_fd()) == libc::getpgrp() }
}

pub(super) fn requested(no_browser: bool) -> bool {
    !no_browser
        && (std::io::stdin().is_terminal()
            || std::io::stdout().is_terminal()
            || std::io::stderr().is_terminal())
        && local_desktop()
}

fn loopback_url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/")
}

pub(super) fn recognized_login_page(page: &str) -> bool {
    page.contains("Soulsteads · Agent Messaging")
        && [
            "name=\"access_key\"",
            "action=\"/owner/enroll\"",
            "action=\"/owner/login\"",
        ]
        .iter()
        .any(|field| page.contains(field))
}

/// Called only after native setup has confirmed the local Workspace is ready.
pub(super) fn launch(port: u16) {
    if port < 1024 || !local_desktop() {
        return;
    }
    #[cfg(target_os = "linux")]
    let opener = "xdg-open";
    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let opener = "";
    if opener.is_empty() {
        return;
    }
    let mut command = Command::new(opener);
    command
        .arg(loopback_url(port))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_clear();
    // The user's desktop/session discovery environment is sufficient; do
    // not copy provider credentials, bot tokens, or arbitrary shell hooks.
    for key in [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CONFIG_DIRS",
        "XDG_DATA_DIRS",
        "TERM_PROGRAM",
        "TMPDIR",
    ] {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    // The short-lived service installer may exit immediately after launch.
    // Detach just the desktop helper from its controlling terminal so the
    // terminal's SIGHUP cannot kill it before it opens the ready URL.
    // SAFETY: the child-side closure calls only the async-signal-safe setsid
    // syscall and reports errno; it does not touch shared parent state.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    match command.spawn() {
        Ok(mut child) => {
            println!(
                "Opening the local Workspace in your browser. If it does not appear, use the printed URL."
            );
            // Reap the desktop helper even when foreground Messaging keeps
            // running. Never wait on it before making the Workspace usable.
            let _ = std::thread::Builder::new()
                .name("workspace-browser-opener".into())
                .spawn(move || {
                    if let Ok(status) = child.wait()
                        && !status.success()
                    {
                        eprintln!("Browser could not open; use the printed Workspace URL.");
                    }
                });
        }
        Err(_) => eprintln!("Browser could not open; use the printed Workspace URL."),
    }
}

/// Foreground setup execs the real service. Let its actual HTTP router answer
/// before opening anything, and cancel this bounded task when the service ends.
pub(super) fn foreground_after_ready(address: SocketAddr) -> Option<tokio::task::JoinHandle<()>> {
    let port = address.port();
    if address.ip() != Ipv4Addr::LOCALHOST
        || port < 1024
        || !env::var(FOREGROUND_PORT).is_ok_and(|value| value == port.to_string())
        || !local_desktop()
    {
        return None;
    }
    Some(tokio::spawn(async move {
        let Ok(client) = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(1))
            .build()
        else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        let login = format!("{}login", loopback_url(port));
        while Instant::now() < deadline {
            if let Ok(response) = client.get(&login).send().await
                && response.status().is_success()
                && response
                    .text()
                    .await
                    .is_ok_and(|page| recognized_login_page(&page))
            {
                launch(port);
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        eprintln!(
            "Browser was not opened automatically; use the printed Workspace URL when ready."
        );
    }))
}

#[cfg(test)]
mod tests {
    use super::recognized_login_page;

    #[test]
    fn readiness_admits_only_supported_login_forms() {
        let shell = include_str!("../../assets/workspace-login.html");
        for fields in [
            include_str!("../../assets/workspace-login-key.html"),
            include_str!("../../assets/workspace-owner-enroll.html"),
            include_str!("../../assets/workspace-owner-login.html"),
        ] {
            assert!(recognized_login_page(
                &shell.replace("<!-- login-fields -->", fields)
            ));
        }
        assert!(!recognized_login_page(shell));
        assert!(!recognized_login_page(
            "<form action=\"/owner/login\"></form>"
        ));
    }
}
