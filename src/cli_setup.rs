//! Optional local terminal setup. Collect all input before the existing typed
//! stopped-host transaction; never print a credential or contact providers.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};
use std::{
    fs::{File, OpenOptions},
    io::{IsTerminal, Read, Write},
    os::fd::{AsRawFd, RawFd},
};

const LIMIT: usize = 4096;

struct HiddenTerminal {
    fd: RawFd,
    original: libc::termios,
    restored: bool,
}
impl HiddenTerminal {
    fn new(terminal: &File) -> Result<Self> {
        let fd = terminal.as_raw_fd();
        let mut original = std::mem::MaybeUninit::<libc::termios>::uninit();
        // SAFETY: fd is a live terminal descriptor; tcgetattr initializes
        // the provided termios on success.
        ensure!(
            unsafe { libc::tcgetattr(fd, original.as_mut_ptr()) } == 0,
            "Cannot read local terminal settings"
        );
        let original = unsafe { original.assume_init() };
        let mut hidden = original;
        // Noncanonical input lets us recognize Ctrl-C/Ctrl-D and restore the
        // terminal instead of leaving echo disabled on a normal cancellation.
        hidden.c_lflag &= !(libc::ECHO | libc::ECHONL | libc::ICANON | libc::ISIG | libc::IEXTEN);
        hidden.c_cc[libc::VMIN] = 1;
        hidden.c_cc[libc::VTIME] = 0;
        // SAFETY: the initialized structure and live terminal remain valid.
        ensure!(
            unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &hidden) } == 0,
            "Cannot disable local terminal echo"
        );
        Ok(Self {
            fd,
            original,
            restored: false,
        })
    }

    fn restore(&mut self) -> Result<()> {
        if !self.restored {
            // SAFETY: original settings came from the same live descriptor.
            ensure!(
                unsafe { libc::tcsetattr(self.fd, libc::TCSAFLUSH, &self.original) } == 0,
                "Could not restore terminal settings"
            );
            self.restored = true;
        }
        Ok(())
    }
}
impl Drop for HiddenTerminal {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

fn cancelled() -> anyhow::Error {
    anyhow::anyhow!("Setup cancelled; no settings saved.")
}

fn read_line(terminal: &mut File, hidden: bool) -> Result<String> {
    let mut data = Vec::new();
    let mut overflow = false;
    loop {
        let mut byte = [0];
        let n = match terminal.read(&mut byte) {
            Ok(n) => n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => bail!("Cannot read terminal input; no settings saved."),
        };
        if n == 0 {
            return Err(cancelled());
        }
        match byte[0] {
            b'\n' | b'\r' => break,
            // Ctrl-C, Ctrl-D, Esc, Ctrl-Z in the hidden noncanonical input.
            3 | 4 | 27 | 26 if hidden => return Err(cancelled()),
            8 | 127 if hidden => {
                if let Some(last) = data.pop()
                    && last & 0xc0 == 0x80
                {
                    while data.last().is_some_and(|byte| byte & 0xc0 == 0x80) {
                        data.pop();
                    }
                    data.pop();
                }
            }
            value if data.len() < LIMIT => data.push(value),
            _ => overflow = true,
        }
    }
    ensure!(
        !overflow,
        "Terminal input exceeds the size limit; no settings saved."
    );
    let text = String::from_utf8(data)
        .map_err(|_| anyhow::anyhow!("Invalid terminal input; no settings saved."))?;
    if text == ":cancel" {
        return Err(cancelled());
    }
    Ok(text)
}

fn prompt(terminal: &mut File, label: &str) -> Result<String> {
    write!(terminal, "{label}: ").context("Cannot write local terminal prompt")?;
    terminal
        .flush()
        .context("Cannot write local terminal prompt")?;
    read_line(terminal, false)
}

fn secret(terminal: &mut File, label: &str) -> Result<String> {
    // Disable echo before displaying the prompt. Flush typeahead so a token
    // cannot be consumed from text entered before the hidden prompt.
    let mut guard = HiddenTerminal::new(terminal)?;
    write!(terminal, "{label} (hidden; blank keeps saved value): ")
        .context("Cannot write local terminal prompt")?;
    terminal
        .flush()
        .context("Cannot write local terminal prompt")?;
    let result = read_line(terminal, true);
    guard.restore()?;
    writeln!(terminal).context("Cannot write local terminal prompt")?;
    result
}

fn yes(terminal: &mut File, label: &str) -> Result<bool> {
    let answer = prompt(terminal, label)?;
    match answer.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => Ok(true),
        "" | "n" | "no" => Ok(false),
        _ => bail!("Enter yes or no; no settings saved."),
    }
}

pub(crate) fn interactive_connector(
    connector: &str,
) -> Result<(Map<String, Value>, Map<String, Value>)> {
    let (name, server, credentials): (&str, Option<(&str, &str)>, &[(&str, &str)]) = match connector
    {
        "telegram" => ("Telegram", None, &[("token", "Bot token")]),
        "slack" => (
            "Slack",
            None,
            &[
                ("botToken", "Bot token"),
                ("appToken", "App-level Socket Mode token"),
            ],
        ),
        "discord" => ("Discord", None, &[("botToken", "Bot token")]),
        "matrix" if cfg!(feature = "platform-sdks") => (
            "Matrix",
            Some((
                "homeserver",
                "Host-reviewed homeserver URL (blank keeps saved value)",
            )),
            &[("accessToken", "Access token")],
        ),
        "mattermost" => (
            "Mattermost",
            Some(("url", "Host-reviewed server URL (blank keeps saved value)")),
            &[("token", "Bot token")],
        ),
        "whatsapp" if cfg!(feature = "platform-sdks") => ("WhatsApp", None, &[]),
        "matrix" | "whatsapp" => {
            bail!("This build does not include the requested connector; no settings saved.")
        }
        _ => bail!("Choose a supported chat connector; browser owner enrollment is separate."),
    };
    ensure!(
        std::io::stdin().is_terminal(),
        "Interactive setup requires a local terminal; use --details-stdin for scripts."
    );
    let mut terminal = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| anyhow::anyhow!("Interactive setup requires a local controlling terminal."))?;
    writeln!(
        terminal,
        "Set up {name}. Stop Messaging first. Enter :cancel or press Ctrl-C to cancel. Nothing is saved until confirmation."
    )?;
    if connector == "whatsapp" {
        writeln!(
            terminal,
            "WhatsApp uses linked-device pairing after startup, not a bot token."
        )?;
    }
    let users = prompt(
        &mut terminal,
        "Allowed user IDs (comma-separated, required)",
    )?;
    let users: Vec<_> = users.split(',').map(str::trim).collect();
    ensure!(
        !users.is_empty() && users.iter().all(|user| !user.is_empty()),
        "Enter explicit allowed user IDs; no settings saved."
    );
    let mut details = Map::new();
    if let Some((key, label)) = server {
        let input = prompt(&mut terminal, label)?;
        if !input.trim().is_empty() {
            details.insert(key.to_owned(), json!(input.trim()));
        }
    }
    for &(key, label) in credentials {
        let input = secret(&mut terminal, label)?;
        if !input.is_empty() {
            details.insert(key.to_owned(), json!(input));
        }
    }
    let enabled = yes(
        &mut terminal,
        "Enable this connector when Messaging starts? [y/N]",
    )?;
    ensure!(
        yes(&mut terminal, "Save these settings? [y/N]")?,
        "Setup cancelled; no settings saved."
    );
    let values = Map::from_iter([
        ("allowedUsers".into(), json!(users)),
        ("enabled".into(), json!(enabled)),
    ]);
    Ok((values, details))
}
