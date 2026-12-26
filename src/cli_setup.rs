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
    anyhow::anyhow!("Setup cancelled; current stage was not saved.")
}

fn read_line(terminal: &mut File, hidden: bool) -> Result<String> {
    let mut data = Vec::new();
    let mut overflow = false;
    loop {
        let mut byte = [0];
        let n = match terminal.read(&mut byte) {
            Ok(n) => n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => bail!("Cannot read terminal input; current stage was not saved."),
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
        "Terminal input exceeds the size limit; current stage was not saved."
    );
    let text = String::from_utf8(data)
        .map_err(|_| anyhow::anyhow!("Invalid terminal input; current stage was not saved."))?;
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
    hidden_input(terminal, label, "hidden; blank keeps saved value")
}

fn hidden_input(terminal: &mut File, label: &str, hint: &str) -> Result<String> {
    // Disable echo before displaying the prompt. Flush typeahead so a token
    // cannot be consumed from text entered before the hidden prompt.
    let mut guard = HiddenTerminal::new(terminal)?;
    write!(terminal, "{label} ({hint}): ").context("Cannot write local terminal prompt")?;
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
        _ => bail!("Enter yes or no; current stage was not saved."),
    }
}

pub(crate) const FIRST_REPLY_GUIDANCE: &str = "Before enabling optional chat apps, start Messaging and get a real reply in Private Workspace. Save app credentials while disabled; explicitly test token-based identity separately, then enable and restart. WhatsApp pairs after startup. Offline setup cannot verify model replies, app authentication or message delivery.";
pub(crate) const HOST_MANAGED_MODEL_GUIDANCE: &str = "Generated model correction is host managed while an external connector is enabled. Stop Messaging and review the saved model, approved endpoint and connector plan on the host; this command will not change them automatically.";

pub(crate) fn external_connectors_enabled(agent: &Value) -> bool {
    agent["connectors"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|row| row["id"] != "web" && row["enabledInConfig"] == true)
}

pub(crate) fn readiness(agent: &Value) -> Value {
    let default = agent["defaultBackend"].as_str();
    let selected = agent["backends"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["id"].as_str() == default && default.is_some());
    let model = match selected {
        Some(row) if row["sessionDefaults"]["model"].is_string() => "saved",
        Some(_) => "runtime_managed",
        None => "unconfigured",
    };
    json!({"defaultModel":model,"modelReply":"not_checked_offline","externalConnectorsEnabled":external_connectors_enabled(agent),"generatedModelConfigured":selected.is_some_and(|row| row["generatedModelConfigured"] == true)})
}

pub(crate) fn first_reply_summary(agent: &Value) -> Vec<&'static str> {
    let summary = readiness(agent);
    let model = match summary["defaultModel"].as_str() {
        Some("saved") => "Default model: saved; actual model reply not checked offline.",
        Some("runtime_managed") => {
            "Default model: runtime managed; actual model reply not checked offline."
        }
        _ => "Default model: not configured; actual model reply not checked offline.",
    };
    let mut lines = vec![model, FIRST_REPLY_GUIDANCE];
    if summary["externalConnectorsEnabled"] == true {
        lines.push("External chat apps are enabled in saved settings; running activation and delivery are not checked.");
        if summary["generatedModelConfigured"] == true {
            lines.push(HOST_MANAGED_MODEL_GUIDANCE);
        }
    }
    lines
}

pub(crate) fn credential_summary(connector: &Value) -> &'static str {
    if connector.get("unavailable").is_some() {
        "credentials unavailable in this build"
    } else if connector["id"] == "web" {
        "owner login is separate"
    } else if connector["usesPairing"] == true {
        "linked-device pairing; not checked offline"
    } else if connector["credentialConfigured"] == true {
        "credentials configured; authentication not checked offline"
    } else {
        "credentials missing or unresolved; authentication not checked offline"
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
            bail!(
                "This build does not include the requested connector; current stage was not saved."
            )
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
        "Enter explicit allowed user IDs; current stage was not saved."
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
    writeln!(terminal, "{FIRST_REPLY_GUIDANCE}")?;
    let enabled = yes(
        &mut terminal,
        "Enable this connector when Messaging starts? [y/N]",
    )?;
    ensure!(
        yes(&mut terminal, "Save these settings? [y/N]")?,
        "Setup cancelled; current stage was not saved."
    );
    let values = Map::from_iter([
        ("allowedUsers".into(), json!(users)),
        ("enabled".into(), json!(enabled)),
    ]);
    Ok((values, details))
}

/// Stopped generated native profile via the same fixed host-approved helper
/// used by browser onboarding. Never read or print the host key here.
pub(crate) fn complete_native_profile(
    path: &std::path::Path,
    agent: &str,
    protocol: &str,
    model: &str,
    use_host_key: bool,
    port: Option<u16>,
) -> Result<()> {
    ensure!(
        agent == "local"
            && path.file_name().and_then(|name| name.to_str()) == Some("workspace.json"),
        "Generated native setup requires the standalone setup-only local Workspace."
    );
    let root = path.parent().context("Missing Workspace root")?;
    soulsteads_messaging::workspace::setup::complete_generated_harness(
        root,port,protocol,model,use_host_key,std::env::vars().collect()
    ).map_err(|_|anyhow::anyhow!(
        "Native profile could not be saved. Stop Messaging; use the unchanged setup-only Workspace with its first-owner code already issued. Check the saved port, trusted native Harness launcher, explicit safe HARNESS_BASE_URL, protocol/model and optional HARNESS_API_KEY host reference. Inspect saved status before retrying."
    ))
}

pub(crate) const MODEL_REPLACEMENT_SAVED: &str = "Saved corrected native model in a new private profile at the same reviewed endpoint. Previous chat and profile retained. Restart Messaging separately, then start a new chat to test the model. No live provider was contacted.";

pub(crate) fn replace_native_model(
    path: &std::path::Path,
    agent: &str,
    protocol: &str,
    model: &str,
    use_host_key: bool,
    reviewed: [u8; 32],
) -> Result<()> {
    ensure!(
        agent == "local",
        "Model correction is only available for the dedicated local generated Harness profile."
    );
    // The shared helper revalidates the exact reviewed setup and stopped
    // owner journal under locks. Its errors are already categorized/redacted.
    soulsteads_messaging::workspace::replace_generated_model_offline_reviewed(
        path,
        std::env::vars().collect(),
        protocol,
        model,
        use_host_key,
        reviewed,
    )
}

/// Guided host setup uses the exact typed stopped writer used by script flags.
/// Every stage is separately confirmed; no hidden service start or probe.
pub(crate) async fn wizard(path: &std::path::Path, agent: &str) -> Result<()> {
    use soulsteads_messaging::workspace::{
        ConfigurationEditor, OfflineChange, configure_offline_reviewed,
        setup::{self, Backend, Mode, Request},
    };
    use std::path::PathBuf;

    ensure!(
        std::io::stdin().is_terminal(),
        "Guided setup requires a local terminal; use workspace setup and workspace configure --help for scripts."
    );
    let mut tty = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(|_| anyhow::anyhow!("Guided setup requires a local controlling terminal."))?;
    writeln!(
        tty,
        "Welcome to headless Workspace setup. Stop Messaging before saving. Each confirmed stage is saved separately. Skip or :cancel leaves the current unsaved stage unchanged; earlier saved stages remain. No backend or connector will start, and no provider will be contacted."
    )?;
    let mut saved = 0;
    let result: Result<()> = async {
        loop {
            let (status, reviewed) = ConfigurationEditor::inspect_setup_revision(path, std::env::vars().collect())
                .map_err(|_| anyhow::anyhow!("Check the owner-only Workspace manifest. To prepare a new Workspace, run workspace setup --prepare --setup-only, then rerun this wizard."))?;
            if status["setupOnly"] == true {
                ensure!(agent == "local" && path.file_name().and_then(|name| name.to_str()) == Some("workspace.json"),
                    "Complete this setup-only Workspace using the original workspace setup directory and explicit --backend.");
                writeln!(tty, "First, choose your installed backend. Completion preserves owner enrollment and starts nothing.")?;
                writeln!(tty, "codex, claude, opencode, pi, copilot, soulsteads (native Harness with reviewed config/home)")?;
                let choice = prompt(&mut tty, "Backend ID (blank to finish)")?;
                let backend = match choice.trim() {
                    "" => break,
                    "codex" => Backend::Codex,
                    "claude" => Backend::Claude,
                    "opencode" => Backend::Opencode,
                    "pi" => Backend::Pi,
                    "copilot" => Backend::Copilot,
                    "soulsteads" => Backend::Soulsteads,
                    _ => bail!("Choose a listed backend; this stage was not saved."),
                };
                if backend == Backend::Soulsteads {
                    let choice = prompt(&mut tty, "Native Harness profile: existing reviewed config/home or new dedicated restricted profile [existing/new]")?;
                    match choice.trim() {
                        "new" => {
                            writeln!(tty, "Set HARNESS_BASE_URL explicitly in the host environment before running this wizard. That reviewed endpoint is pinned into the new private profile; future native requests use it. No raw model key is collected here.")?;
                            let protocol=prompt(&mut tty, "Provider protocol (openai-compat or openai-responses)")?;
                            let model=prompt(&mut tty, "Model ID")?;
                            let use_host_key=yes(&mut tty,"Use the explicit host HARNESS_API_KEY reference? [y/N]")?;
                            if !yes(&mut tty,"Save dedicated reviewed native profile and complete first setup? [y/N]")? {break;}
                            complete_native_profile(path,agent,protocol.trim(),model.trim(),use_host_key,None)?;
                            saved+=1;
                            continue;
                        }
                        "" | "existing" => {},
                        _ => bail!("Choose existing or new; this stage was not saved."),
                    }
                }
                let (harness_config, harness_home, agent_directory) = if backend == Backend::Soulsteads {
                    let config = prompt(&mut tty, "Reviewed native Harness configuration path")?;
                    let home = prompt(&mut tty, "Reviewed private native Harness state directory")?;
                    ensure!(!config.is_empty() && !home.is_empty(), "Native Harness requires both reviewed paths.");
                    (Some(PathBuf::from(config)), Some(PathBuf::from(home)), None)
                } else {
                    let directory = prompt(&mut tty, "Existing reviewed agent directory (absolute path; blank uses dedicated files directory)")?;
                    (None, None, (!directory.trim().is_empty()).then(|| PathBuf::from(directory.trim())))
                };
                if !yes(&mut tty, "Save reviewed backend and complete first setup? [y/N]")? { break; }
                setup::run(Request {
                    directory: path.parent().map(PathBuf::from), backend: Some(backend),
                    harness_config, harness_home, port: None, agent_directory,
                    setup_only: false, complete: true, mode: Mode::Prepare, no_browser: true,
                }).await.map_err(|_| anyhow::anyhow!("Setup could not complete. Stop Messaging, issue the first-owner enrollment code if not already issued, check the installed backend and reviewed directory/configuration, then inspect saved status before retrying."))?;
                saved += 1;
                continue;
            }
            let selected = status["agents"].as_array().into_iter().flatten()
                .find(|row| row["id"].as_str() == Some(agent)).context("Choose a saved Workspace agent with --agent")?;
            writeln!(tty, "\nSaved default backend: {}. No live connection checked.",
                selected["defaultBackend"].as_str().unwrap_or("unconfigured"))?;
            let replacement_supported=agent=="local" && status["generatedModelReplacementSupported"]==true;
            for line in first_reply_summary(selected) { writeln!(tty, "{line}")?; }
            writeln!(tty, "1. Backend, model and reasoning effort\n2. Native Harness endpoint preset\n3. Agent working directory\n4. Chat connector\n5. Finish")?;
            if replacement_supported {
                writeln!(tty, "6. Correct generated native Harness model (same reviewed endpoint, new chat)")?;
            }
            let choice = prompt(&mut tty, if replacement_supported {"Choose a stage [1-6] (blank finishes)"} else {"Choose a stage [1-5] (blank finishes)"})?;
            let edit = match choice.trim() {
                "6" if replacement_supported => {
                    writeln!(tty, "The host-reviewed model endpoint stays unchanged. This creates a new private profile; the old profile and chat are retained. Restart separately and start a new chat. No provider will be contacted and no raw key will be collected.")?;
                    let protocol=prompt(&mut tty, "Provider protocol (openai-compat or openai-responses)")?;
                    let model=prompt(&mut tty, "Model ID")?;
                    let authentication=prompt(&mut tty, "Model authentication (host-key or no-key)")?;
                    let use_host_key=match authentication.trim() {
                        "host-key"=>true,
                        "no-key"=>false,
                        _=>bail!("Choose host-key or no-key explicitly; current stage was not saved."),
                    };
                    if !yes(&mut tty,"Save corrected model, keeping previous history and requiring a new chat after restart? [y/N]")? {continue;}
                    replace_native_model(path,agent,protocol.trim(),model.trim(),use_host_key,reviewed)?;
                    saved+=1;
                    writeln!(tty,"{MODEL_REPLACEMENT_SAVED}")?;
                    continue;
                }
                "" | "5" => break,
                "1" => {
                    writeln!(tty, "Installed launchers (not provider sign-in):")?;
                    for backend in selected["backends"].as_array().into_iter().flatten()
                        .filter(|row| row["launcherAvailable"] == true) {
                        writeln!(tty, "  {}", backend["id"].as_str().unwrap_or_default())?;
                    }
                    let backend = prompt(&mut tty, "Backend ID (blank skips this stage)")?;
                    if backend.trim().is_empty() { continue; }
                    let backend = backend.trim().to_owned();
                    let profile = selected["backends"].as_array().into_iter().flatten()
                        .find(|row| row["id"].as_str() == Some(&backend) && row["launcherAvailable"] == true)
                        .context("Choose an installed backend; this stage was not saved.")?;
                    let mut values = Map::new();
                    if backend == "soulsteads" && profile.get("generatedNativeProfile").is_some() {
                        if replacement_supported {
                            writeln!(tty, "Generated model defaults are pinned. Use stage 6 to correct the generated native model.")?;
                        } else {
                            writeln!(tty, "This generated native profile pins its reviewed endpoint and model. Model correction is host managed for this saved setup.")?;
                        }
                    } else if backend == "soulsteads" && profile.get("endpointPresets").is_some() {
                        writeln!(tty, "Model is bound to the reviewed endpoint preset. Use stage 2 to change it.")?;
                    } else {
                        writeln!(tty, "Optional new-session IDs are validated by the backend when a real session starts; this wizard does not discover remote models.")?;
                        for (key, label) in [("model", "Model ID (blank keeps saved; :default clears)"),
                            ("reasoningEffort", "Reasoning effort ID (blank keeps saved; :default clears)")] {
                            let value = prompt(&mut tty, label)?;
                            if value == ":default" { values.insert(key.into(), Value::Null); }
                            else if !value.trim().is_empty() { values.insert(key.into(), json!(value.trim())); }
                        }
                    }
                    if !yes(&mut tty, "Save this backend/defaults? [y/N]")? { continue; }
                    OfflineChange::Backend { backend, values }
                }
                "2" => {
                    let profile = selected["backends"].as_array().into_iter().flatten()
                        .find(|row| row["id"] == "soulsteads" && row["launcherAvailable"] == true);
                    let Some(profile) = profile else {
                        writeln!(tty, "No admitted native Harness launcher. Configure its reviewed local profile first; other backends manage endpoints in their own runtime.")?;
                        continue;
                    };
                    if let Some(generated)=profile.get("generatedNativeProfile") {
                        writeln!(tty, "Generated native model: {} · {}. Reviewed endpoint pinned (not shown). {}",
                            generated["model"].as_str().unwrap_or("unavailable"),
                            generated["kind"].as_str().unwrap_or("unavailable"),
                            if replacement_supported { "Use stage 6 to correct the model at the same endpoint; a different endpoint requires separate host review." } else { "Model correction remains host managed for this saved setup." })?;
                        continue;
                    }
                    let catalog = &profile["endpointPresets"];
                    writeln!(tty, "Reviewed native Harness presets (saved only):")?;
                    for preset in catalog["presets"].as_array().into_iter().flatten() {
                        writeln!(tty, "  {}{}", preset["id"].as_str().unwrap_or_default(),
                            if preset["id"] == catalog["selected"] { " (selected)" } else { "" })?;
                    }
                    let preset = prompt(&mut tty, "Preset ID, :enroll for a new reviewed preset, or blank to skip")?;
                    if preset.trim().is_empty() { continue; }
                    if preset == ":enroll" {
                        writeln!(tty, "Future selection can send existing provider credentials and prompts to this host-reviewed destination. The first preset must exactly match the current native endpoint and model; additional presets are enrolled without selecting them.")?;
                        let id = prompt(&mut tty, "New preset ID")?;
                        let endpoint = hidden_input(&mut tty, "Reviewed endpoint URL", "hidden; required")?;
                        let model = prompt(&mut tty, "Model ID (required)")?;
                        ensure!(!id.trim().is_empty() && !endpoint.is_empty() && !model.trim().is_empty(), "Preset ID, endpoint and model are required; this stage was not saved.");
                        if !yes(&mut tty, "Enroll this reviewed endpoint preset? [y/N]")? { continue; }
                        OfflineChange::EnrollEndpoint { preset: id.trim().into(), details: Map::from_iter([
                            ("baseUrl".into(), json!(endpoint)), ("model".into(), json!(model.trim()))
                        ]) }
                    } else {
                        ensure!(catalog["presets"].as_array().into_iter().flatten()
                            .any(|row| row["id"].as_str() == Some(preset.trim())), "Choose a reviewed preset ID; this stage was not saved.");
                        if !yes(&mut tty, "Select this reviewed preset for future native sessions? [y/N]")? { continue; }
                        OfflineChange::SelectEndpoint { preset: preset.trim().into() }
                    }
                }
                "3" => {
                    writeln!(tty, "Approved directory labels (paths are not printed):")?;
                    for directory in selected["directory"]["choices"].as_array().into_iter().flatten()
                        .filter(|row| row["available"] == true) {
                        writeln!(tty, "  {}{}", directory["id"].as_str().unwrap_or_default(),
                            if directory["id"] == selected["directory"]["selected"] { " (selected)" } else { "" })?;
                    }
                    let choice = prompt(&mut tty, "Directory label, @default, :enroll for a reviewed path, or blank to skip")?;
                    if choice.trim().is_empty() { continue; }
                    let (choice, path, working_directory) = if choice == ":enroll" {
                        let label = prompt(&mut tty, "New directory label")?;
                        let path = prompt(&mut tty, "Existing canonical absolute directory")?;
                        let working = prompt(&mut tty, "Separate reviewed canonical working directory for a profile (blank if not needed)")?;
                        ensure!(!label.trim().is_empty() && !path.trim().is_empty(), "Label and existing path required.");
                        (label.trim().to_owned(), Some(PathBuf::from(path.trim())), (!working.trim().is_empty()).then(|| PathBuf::from(working.trim())))
                    } else {
                        (choice.trim().to_owned(), None, None)
                    };
                    let confirmed = yes(&mut tty, "Explicitly confirm use even if the directory type cannot be identified? [y/N]")?;
                    if !yes(&mut tty, "Save this reviewed working directory? [y/N]")? { continue; }
                    OfflineChange::Directory { choice, path, working_directory, confirmed }
                }
                "4" => {
                    writeln!(tty, "Optional chat connectors (saved status; not authenticated):")?;
                    for row in selected["connectors"].as_array().into_iter().flatten()
                        .filter(|row| row["id"] != "web" && row.get("unavailable").is_none()) {
                        writeln!(tty, "  {}: {}; {}", row["id"].as_str().unwrap_or_default(),
                            if row["enabledInConfig"] == true { "enabled in saved config" } else { "disabled in saved config" }, credential_summary(row))?;
                    }
                    let connector = prompt(&mut tty, "Connector ID (blank to skip)")?;
                    let connector = connector.trim().to_owned();
                    if connector.is_empty() { continue; }
                    let card = selected["connectors"].as_array().into_iter().flatten()
                        .find(|row| row["id"].as_str() == Some(&connector) && connector != "web" && row.get("unavailable").is_none())
                        .context("Choose an available chat connector.")?;
                    ensure!(!card["setupRequirements"].as_array().into_iter().flatten().any(|requirement|
                        requirement["key"] == "allowedUsers" && requirement["hostManaged"] == true),
                        "This connector has an explicit host allow-all policy. Change that policy on the host first.");
                    let (values, details) = interactive_connector(&connector)?;
                    OfflineChange::Connector { connector, values, details }
                }
                _ => {
                    writeln!(tty, "{}", if replacement_supported {"Choose 1 through 6."} else {"Choose 1 through 5."})?;
                    continue;
                }
            };
            configure_offline_reviewed(path, std::env::vars().collect(), agent, edit, reviewed)?;
            saved += 1;
            writeln!(tty, "Stage saved. Start or restart Messaging separately.")?;
        }
        Ok(())
    }.await;
    writeln!(
        tty,
        "{saved} confirmed stage(s) saved during this wizard.{}",
        if saved > 0 {
            " Earlier saved stages remain. Start or restart Messaging separately; no live connection was tested."
        } else {
            " No stage was saved by the wizard."
        }
    )?;
    result
}
