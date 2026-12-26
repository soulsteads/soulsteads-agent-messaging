use anyhow::{Result, bail, ensure};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, OpenOptions},
    io::{self, Read},
    path::Path,
};

pub fn defaults() -> Value {
    serde_json::from_str(include_str!("defaults.json")).expect("embedded default configuration")
}

const CONFIG_FILENAME: &str = "soulsteads-messaging.json";
pub(crate) const AGENT_NETWORK_GUIDANCE: &str = "Enabled agentMessaging.tools requires the agent-network build feature. Use a feature-enabled build or set agentMessaging.tools.enabled to false.";

/// Diagnostics that may be printed directly. Messages are fixed strings or
/// `Message` values built only from setting names, environment variable
/// names, a configuration file name, a backend name, and parser
/// line/column details. They never include credential values or backend
/// output.
#[derive(Debug)]
pub enum Diagnostic {
    ReadConfig,
    InvalidConfig,
    MissingAgentNetwork,
    Message(String),
}

impl Diagnostic {
    pub fn message(message: impl Into<String>) -> anyhow::Error {
        Self::Message(message.into()).into()
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadConfig => formatter.write_str("Cannot read the configuration file."),
            Self::InvalidConfig => {
                formatter.write_str("The configuration file must contain a valid JSON object.")
            }
            Self::MissingAgentNetwork => formatter.write_str(AGENT_NETWORK_GUIDANCE),
            Self::Message(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for Diagnostic {}

/// Name only the file, not its directory: the operator knows where they ran
/// the command or which `--config` they passed, and full paths need not be
/// copied into service logs.
fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| CONFIG_FILENAME.to_owned())
}

fn parse_config_file(label: &str, input: &str) -> Result<Value> {
    // serde_json errors carry a reason plus line/column, never the input.
    let supplied: Value = serde_json::from_str(input).map_err(|error| {
        Diagnostic::message(format!(
            "{label}: configuration must contain a valid JSON object ({error}). Fix the file; no defaults were substituted."
        ))
    })?;
    if !supplied.is_object() {
        return Err(Diagnostic::message(format!(
            "{label}: configuration must contain a valid JSON object, not an array or scalar. Fix the file; no defaults were substituted."
        )));
    }
    // Reject duplicate members before Value's map semantics lose them.
    crate::settings::parse_object(input).map_err(|_| {
        Diagnostic::message(format!(
            "{label}: configuration must contain a valid JSON object without duplicate keys. Fix the file; no defaults were substituted."
        ))
    })
}

fn finish_config_file(
    label: &str,
    supplied: Value,
    env: &BTreeMap<String, String>,
) -> Result<Value> {
    if supplied.get("agents").is_some() {
        // Leave interpolation and defaults to each individual agent config.
        return Ok(supplied);
    }
    // Wrong-typed sections/fields must fail here, before the normalizer's
    // legacy coercions can silently replace them with defaults. Unknown
    // keys only warn; the caller prints those from the normalized config.
    validate_config_shape(&supplied)
        .map_err(|error| Diagnostic::message(format!("{label}: {error}")))?;
    normalize(supplied, env).map_err(|error| {
        if error.is::<Diagnostic>() {
            error
        } else {
            Diagnostic::message(format!("{label}: {error}"))
        }
    })
}

/// Load a configuration file for `--check-config`/`--check-startup`. An
/// invalid file is reported by name instead of falling back to defaults; a
/// genuinely absent auto-discovered file still means the defaults.
pub fn load_for_check(
    cwd: &Path,
    path: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> Result<Value> {
    let discovered = cwd.join(CONFIG_FILENAME);
    let explicit = path.is_some();
    let path = path.unwrap_or(&discovered);
    let label = file_label(path);
    let input = match fs::read_to_string(path) {
        Ok(input) => input,
        Err(error) if !explicit && error.kind() == io::ErrorKind::NotFound => {
            return Ok(defaults());
        }
        Err(error) => {
            return Err(Diagnostic::message(format!(
                "{label}: cannot read the configuration file ({}).",
                error.kind()
            )));
        }
    };
    finish_config_file(&label, parse_config_file(&label, &input)?, env)
}

#[derive(Default)]
pub struct Loader {
    cached: Option<Value>,
}
impl Loader {
    pub fn clear(&mut self) {
        self.cached = None;
    }
    pub fn load(
        &mut self,
        cwd: &std::path::Path,
        path: Option<&std::path::Path>,
        env: &BTreeMap<String, String>,
    ) -> Result<Value> {
        if let Some(cached) = &self.cached {
            return Ok(cached.clone());
        }
        let explicit = path.is_some();
        let path = path
            .map(std::path::Path::to_owned)
            .unwrap_or_else(|| cwd.join(CONFIG_FILENAME));
        let label = file_label(&path);
        // An existing configuration file that cannot be read or parsed is
        // an operator error, whether it was named with --config or
        // auto-discovered. Silently substituting defaults would start a
        // different bridge than the one configured (or none at all) with
        // no hint that the file was the problem. Only a genuinely absent
        // auto-discovered file means "use the defaults".
        let loaded = match std::fs::read_to_string(&path) {
            Ok(input) => finish_config_file(&label, parse_config_file(&label, &input)?, env)?,
            Err(error) if !explicit && error.kind() == io::ErrorKind::NotFound => defaults(),
            Err(error) => {
                return Err(Diagnostic::message(format!(
                    "{label}: cannot read the configuration file ({}).",
                    error.kind()
                )));
            }
        };
        self.cached = Some(loaded.clone());
        Ok(loaded)
    }
}

const SETTINGS_FILE_LIMIT: u64 = 1024 * 1024;

pub(crate) fn read_settings_file(path: &Path) -> io::Result<Vec<u8>> {
    let check_file = |metadata: fs::Metadata| {
        if !metadata.is_file() || metadata.len() > SETTINGS_FILE_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid settings file type or size",
            ));
        }
        Ok(())
    };
    check_file(fs::metadata(path)?)?;
    let mut options = OpenOptions::new();
    options.read(true);
    // The path may have changed between metadata and open.
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    check_file(file.metadata()?)?;
    let mut bytes = Vec::new();
    file.take(SETTINGS_FILE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > SETTINGS_FILE_LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Settings file exceeds size limit",
        ));
    }
    Ok(bytes)
}

pub fn project_environment(
    cwd: &Path,
    ambient: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>> {
    project_environment_with(cwd, ambient, |path| {
        // Preserve legacy startup behavior, including empty /dev/null links.
        let metadata = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => bail!("Cannot read environment file"),
        };
        if metadata.len() > SETTINGS_FILE_LIMIT {
            bail!("Environment file exceeds size limit");
        }
        dotenvy::from_path_iter(path)
            .map(Some)
            .map_err(|_| anyhow::anyhow!("Cannot parse environment file"))
    })
}

pub(crate) fn settings_environment(
    cwd: &Path,
    ambient: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>> {
    project_environment_with(cwd, ambient, |path| match read_settings_file(path) {
        Ok(bytes) => Ok(Some(dotenvy::from_read_iter(io::Cursor::new(bytes)))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => bail!("Cannot read environment file"),
    })
}

fn project_environment_with<R: Read>(
    cwd: &Path,
    ambient: BTreeMap<String, String>,
    read: impl Fn(&Path) -> Result<Option<dotenvy::Iter<R>>>,
) -> Result<BTreeMap<String, String>> {
    let mut result = ambient.clone();
    let mut files = vec![".env".to_owned()];
    let mode = ambient
        .get("NODE_ENV")
        .map(String::as_str)
        .unwrap_or("development");
    if ["development", "production", "test"].contains(&mode) {
        files.push(format!(".env.{mode}"));
    }
    if mode != "test" {
        files.push(".env.local".into());
    }
    for file in files {
        let Some(entries) = read(&cwd.join(file))? else {
            continue;
        };
        for entry in entries {
            let (key, value) =
                entry.map_err(|_| anyhow::anyhow!("Cannot parse environment assignment"))?;
            if !ambient.contains_key(&key) {
                result.insert(key, value);
            }
        }
    }
    Ok(result)
}

pub const LEGACY_WEB_RETIRED_HINT: &str =
    "Legacy web chat was removed. Disable web.enabled and configure Private Workspace (docs/PRIVATE-WORKSPACE.md).";

#[derive(Debug)]
pub struct LegacyWebRetired;

impl std::fmt::Display for LegacyWebRetired {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(LEGACY_WEB_RETIRED_HINT)
    }
}

impl std::error::Error for LegacyWebRetired {}

pub fn reject_legacy_web(config: &Value) -> Result<()> {
    if boolean(&config["web"], "enabled") {
        bail!(LegacyWebRetired);
    }
    Ok(())
}

/// Checks whether this build supports the enabled SDK connectors.
pub fn validate_platform_sdk_support(config: &Value) -> Result<()> {
    if !cfg!(feature = "platform-sdks")
        && ["matrix", "whatsapp"]
            .iter()
            .any(|platform| boolean(&config[*platform], "enabled"))
    {
        bail!("Enabled connector requires platform-sdks build feature");
    }
    Ok(())
}
pub fn apply_runtime_overrides(config: &mut Value, env: &BTreeMap<String, String>) -> Result<()> {
    apply_runtime_overrides_with(config, env, |_, _| {})
}

pub(crate) fn apply_runtime_overrides_with(
    config: &mut Value,
    env: &BTreeMap<String, String>,
    mut applied: impl FnMut(&str, &str),
) -> Result<()> {
    for (platform, field, name, environment_first) in [
        ("matrix", "accessToken", "MATRIX_ACCESS_TOKEN", false),
        ("matrix", "password", "MATRIX_PASSWORD", false),
        ("matrix", "userId", "MATRIX_USER_ID", false),
        ("mattermost", "url", "MATTERMOST_URL", false),
        ("mattermost", "token", "MATTERMOST_TOKEN", false),
        ("mattermost", "teamName", "MATTERMOST_TEAM", false),
        ("telegram", "token", "TELEGRAM_BOT_TOKEN", true),
    ] {
        if let Some(value) = env.get(name).filter(|value| !value.is_empty())
            && (environment_first || string(&config[platform], field).is_empty())
        {
            if !config[platform].is_object() {
                bail!("Connector configuration must be an object");
            }
            config[platform][field] = value.clone().into();
            applied(platform, field);
        }
    }
    if let Some(value) = env.get("WHATSAPP_RESPOND_TO_OTHERS") {
        config["whatsapp"]["respondToOthers"] =
            (!["0", "false", "no", "off"].contains(&value.to_lowercase().as_str())).into();
        applied("whatsapp", "respondToOthers");
    }
    Ok(())
}

// These integration credentials are for the gateway, never its child harnesses.
pub(crate) const MATTERMOST_NATIVE_CREDENTIALS: [&str; 3] = [
    "MATTERMOST_NATIVE_PROXY_KEY",
    "MATTERMOST_NATIVE_HELP_TOKEN",
    "MATTERMOST_NATIVE_MODEL_TOKEN",
];

/// Refuse ambiguous remote access at the service boundary. An empty allowlist
/// must never accidentally expose a native harness to every chat participant.
pub fn validate_connector_access(config: &Value, env: &BTreeMap<String, String>) -> Result<()> {
    mattermost_receipt_dir(config)?;
    crate::connectors::mattermost_native::Settings::read(config, env)?;
    crate::connectors::telegram::skill_reviews::settings(config)?;
    validate_connector_conversations(config).map_err(anyhow::Error::msg)?;
    for platform in [
        "matrix",
        "mattermost",
        "telegram",
        "slack",
        "discord",
        "whatsapp",
    ] {
        let connector = &config[platform];
        if connector["enabled"] != true {
            continue;
        }
        let allowed = env
            .get(&format!("{}_ALLOWED_USERS", platform.to_uppercase()))
            .map(|value| crate::runtime::csv(value))
            .filter(|values| !values.is_empty())
            .unwrap_or_else(|| strings(connector, "allowedUsers"));
        if allowed.is_empty() && connector["allowAllUsers"] != true {
            bail!("{platform}: set allowedUsers or explicitly opt in with allowAllUsers=true");
        }
    }
    Ok(())
}

/// Resolve the same project-scoped Discord credential for preflight and live startup.
pub fn discord_bot_token(env: &BTreeMap<String, String>) -> Result<&str> {
    env.get("DISCORD_BOT_TOKEN")
        .map(String::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("Discord connector requires DISCORD_BOT_TOKEN"))
}

// Channel IDs are canonical nonzero Discord snowflakes, not names or JSON numbers.
pub(crate) fn discord_channel_id(id: &str) -> bool {
    id.as_bytes()
        .first()
        .is_some_and(|b| matches!(b, b'1'..=b'9'))
        && id.bytes().all(|b| b.is_ascii_digit())
        && id.parse::<u64>().is_ok()
}

pub(crate) fn discord_channel_ids(value: &Value) -> Option<&[Value]> {
    value.as_array().map(Vec::as_slice).filter(|ids| {
        ids.iter()
            .all(|id| id.as_str().is_some_and(discord_channel_id))
    })
}

pub(crate) struct DiscordNativeCommand {
    pub application: String,
    pub guild: String,
    pub command: String,
}

pub(crate) fn discord_native_help(
    discord: &Value,
) -> std::result::Result<Option<DiscordNativeCommand>, &'static str> {
    discord_native_command(
        discord,
        "nativeHelp",
        "discord.nativeHelp must contain applicationId, guildId, and commandId",
        "discord.nativeHelp IDs must be canonical Discord ID strings",
        "discord.nativeHelp requires a nonempty discord.allowedChannels list",
    )
}

pub(crate) fn discord_native_model(
    discord: &Value,
) -> std::result::Result<Option<DiscordNativeCommand>, &'static str> {
    discord_native_command(
        discord,
        "nativeModel",
        "discord.nativeModel must contain applicationId, guildId, and commandId",
        "discord.nativeModel IDs must be canonical Discord ID strings",
        "discord.nativeModel requires a nonempty discord.allowedChannels list",
    )
}

fn discord_native_command(
    discord: &Value,
    key: &str,
    invalid_shape: &'static str,
    invalid_id: &'static str,
    missing_channels: &'static str,
) -> std::result::Result<Option<DiscordNativeCommand>, &'static str> {
    if discord["enabled"] != true || discord[key].is_null() {
        return Ok(None);
    }
    let binding = discord[key]
        .as_object()
        .filter(|object| object.len() == 3)
        .ok_or(invalid_shape)?;
    let id = |key| {
        binding
            .get(key)
            .and_then(Value::as_str)
            .filter(|id| discord_channel_id(id))
            .map(str::to_owned)
            .ok_or(invalid_id)
    };
    if !discord_channel_ids(&discord["allowedChannels"]).is_some_and(|ids| !ids.is_empty()) {
        return Err(missing_channels);
    }
    Ok(Some(DiscordNativeCommand {
        application: id("applicationId")?,
        guild: id("guildId")?,
        command: id("commandId")?,
    }))
}

pub(crate) fn validate_connector_conversations(
    config: &Value,
) -> std::result::Result<(), &'static str> {
    if config["slack"]["enabled"] == true
        && let Some(value) = config["slack"].get("allowDirectMessages")
        && !value.is_boolean()
    {
        return Err("slack.allowDirectMessages must be a boolean");
    }
    if config["discord"]["enabled"] == true
        && let Some(value) = config["discord"].get("allowedChannels")
        && discord_channel_ids(value).is_none()
    {
        return Err("discord.allowedChannels must be an array of Discord channel ID strings");
    }
    discord_native_help(&config["discord"])?;
    discord_native_model(&config["discord"])?;
    Ok(())
}

pub(crate) fn mattermost_receipt_dir(config: &Value) -> Result<Option<&std::path::Path>> {
    let Some(dir) = config["mattermost"].get("turnReceiptDir") else {
        return Ok(None);
    };
    let path = dir
        .as_str()
        .map(std::path::Path::new)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| anyhow::anyhow!("mattermost.turnReceiptDir must be an absolute path"))?;
    if config["mattermost"]["threadIsolation"] != true {
        bail!("mattermost.turnReceiptDir requires threadIsolation=true");
    }
    Ok(Some(path))
}

pub(crate) fn validate_agent_network_support(
    config: &Value,
) -> std::result::Result<(), Diagnostic> {
    if !cfg!(feature = "agent-network") && config["agentMessaging"]["tools"]["enabled"] == true {
        return Err(Diagnostic::MissingAgentNetwork);
    }
    Ok(())
}

pub(crate) fn validate_agent_tools(config: &Value) -> Result<()> {
    let Some(tools) = config
        .get("agentMessaging")
        .and_then(|value| value.get("tools"))
    else {
        return Ok(());
    };
    let tools = tools
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("agentMessaging.tools must be an object"))?;
    let enabled = tools
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or_else(|| anyhow::anyhow!("agentMessaging.tools.enabled must be a boolean"))?;
    if enabled {
        if config["agentMessaging"]["enabled"] != true {
            bail!("agentMessaging.tools requires agentMessaging.enabled=true");
        }
        if tools.get("harness").and_then(Value::as_str) != Some("codex")
            && tools.get("harness").and_then(Value::as_str) != Some("opencode")
        {
            bail!(
                "agentMessaging.tools.harness must be explicitly set to \"codex\" or \"opencode\" when tools are enabled"
            );
        }
        if tools.get("harness").and_then(Value::as_str) == Some("opencode") {
            let backend = if config["acp"]["backends"]["opencode"].is_object() {
                &config["acp"]["backends"]["opencode"]
            } else {
                &config["acp"]
            };
            if crate::backend::Transport::select("opencode", backend)?
                != crate::backend::Transport::Acp
            {
                bail!("OpenCode agent tools require the ACP transport");
            }
        }
    }
    if tools.get("reviewQueueDir").is_some_and(|path| {
        !enabled
            || !path
                .as_str()
                .is_some_and(|value| std::path::Path::new(value).is_absolute())
    }) {
        bail!("agentMessaging.tools.reviewQueueDir requires enabled tools and an absolute path");
    }
    if tools
        .keys()
        .any(|key| !["enabled", "harness", "reviewQueueDir"].contains(&key.as_str()))
    {
        bail!("agentMessaging.tools contains an unsupported setting");
    }
    Ok(())
}

/// Connector sections that can carry traffic in a single-agent service.
/// Legacy `web` is retired (see `reject_legacy_web`); browser chat is the
/// multi-agent Private Workspace, which does not use this validator.
pub const CONNECTORS: [&str; 6] = [
    "telegram",
    "matrix",
    "mattermost",
    "slack",
    "discord",
    "whatsapp",
];

/// Backends the bridge can actually launch. Keep in sync with the runtime
/// chat backend list; an unknown `defaultBackend` can never serve a prompt.
pub const BACKENDS: [&str; 6] = ["opencode", "codex", "claude", "pi", "copilot", "soulsteads"];

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn shape_error(message: String) -> anyhow::Error {
    Diagnostic::message(message)
}

/// Validate the shape of a supplied or normalized single-agent config:
/// section types, `enabled` booleans, string/array field types, and the
/// selected backend. Wrong types are errors because they otherwise
/// silently disable a connector or fall back to a different backend.
///
/// Unknown keys are returned as warnings, not errors: a config written by
/// a newer build may legitimately carry settings this build does not know,
/// and refusing to start would break forward compatibility. The warning
/// still names the key so a typo such as `telegrm` or `telegram.enable`
/// is visible in `--check-config` output and service logs instead of
/// silently doing nothing.
pub fn validate_config_shape(config: &Value) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    let Some(object) = config.as_object() else {
        return Err(shape_error(
            "configuration must be a JSON object".to_owned(),
        ));
    };
    let defaults = defaults();
    let known_top: Vec<&str> = defaults
        .as_object()
        .expect("object defaults")
        .keys()
        .map(String::as_str)
        .chain(["agentMessaging", "streamTools"])
        .collect();
    for key in object.keys() {
        if !known_top.contains(&key.as_str()) {
            warnings.push(format!(
                "unknown setting \"{key}\" is ignored; check for a typo"
            ));
        }
    }
    // Scalar fields whose wrong type would be silently coerced.
    for key in ["botName", "trigger", "sessionStorePath"] {
        if let Some(value) = object.get(key)
            && !value.is_string()
        {
            return Err(shape_error(format!(
                "{key} must be a string, not {}",
                type_name(value)
            )));
        }
    }
    if let Some(value) = object.get("rateLimitSeconds")
        && !value.is_number()
    {
        return Err(shape_error(format!(
            "rateLimitSeconds must be a number, not {}",
            type_name(value)
        )));
    }
    if let Some(value) = object.get("verboseErrors")
        && !value.is_boolean()
    {
        return Err(shape_error(format!(
            "verboseErrors must be a boolean, not {}",
            type_name(value)
        )));
    }
    // Sections. Legacy toolMessages/web arrays are still accepted by the
    // normalizer; every other section must be an object when present.
    for section in CONNECTORS
        .iter()
        .copied()
        .chain(["acp", "sessionPicker", "agentMessaging"])
    {
        if let Some(value) = object.get(section)
            && !value.is_object()
        {
            return Err(shape_error(format!(
                "{section} must be an object, not {}",
                type_name(value)
            )));
        }
    }
    for section in ["toolMessages", "web"] {
        if let Some(value) = object.get(section)
            && !value.is_object()
            && !value.is_array()
        {
            return Err(shape_error(format!(
                "{section} must be an object, not {}",
                type_name(value)
            )));
        }
    }
    // Per-connector field types and unknown nested keys.
    let extras: [(&str, &[&str]); 9] = [
        ("telegram", &["skillReviews"]),
        ("discord", &["botToken", "allowedChannels", "nativeHelp", "nativeModel"]),
        (
            "slack",
            &["botToken", "appToken", "allowedChannels", "allowDirectMessages"],
        ),
        (
            "mattermost",
            &["turnReceiptDir", "nativeControls", "allowedChannels"],
        ),
        ("matrix", &[]),
        ("whatsapp", &[]),
        ("web", &[]),
        ("sessionPicker", &[]),
        ("toolMessages", &["showOutputFor"]),
    ];
    for (section, extra) in extras {
        let Some(value) = object.get(section).and_then(Value::as_object) else {
            continue;
        };
        if let Some(enabled) = value.get("enabled")
            && !enabled.is_boolean()
        {
            return Err(shape_error(format!(
                "{section}.enabled must be a boolean (true or false), not {}",
                type_name(enabled)
            )));
        }
        if let Some(allow_all) = value.get("allowAllUsers")
            && !allow_all.is_boolean()
        {
            return Err(shape_error(format!(
                "{section}.allowAllUsers must be a boolean (true or false), not {}",
                type_name(allow_all)
            )));
        }
        if let Some(users) = value.get("allowedUsers")
            && !users
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string))
        {
            return Err(shape_error(format!(
                "{section}.allowedUsers must be an array of strings"
            )));
        }
        let known: Vec<&str> = defaults[section]
            .as_object()
            .map(|fields| fields.keys().map(String::as_str).collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .chain(extra.iter().copied())
            .collect();
        for key in value.keys() {
            if !known.contains(&key.as_str()) {
                warnings.push(format!(
                    "unknown setting \"{section}.{key}\" is ignored; check for a typo"
                ));
            }
        }
    }
    Ok(warnings)
}

/// The selected backend must exist and have a launch command. Defaults
/// provide commands for codex/claude/pi/copilot and the top-level `acp`
/// command for opencode; `soulsteads` has no default, so selecting it
/// without `acp.backends.soulsteads.command` can never serve.
pub fn validate_backend(config: &Value) -> Result<Vec<String>> {
    let mut warnings = Vec::new();
    let acp = &config["acp"];
    if acp.is_null() {
        return Ok(warnings);
    }
    let Some(acp) = acp.as_object() else {
        return Err(shape_error(format!(
            "acp must be an object, not {}",
            type_name(&config["acp"])
        )));
    };
    for key in acp.keys() {
        if ![
            "command",
            "args",
            "backendId",
            "profileDir",
            "agentHome",
            "defaultBackend",
            "backends",
            "transport",
            "env",
            "mcpServers",
            "sessionDefaults",
        ]
        .contains(&key.as_str())
        {
            warnings.push(format!(
                "unknown setting \"acp.{key}\" is ignored; check for a typo"
            ));
        }
    }
    let backend = match acp.get("defaultBackend") {
        None => "opencode",
        Some(Value::String(name)) if !name.trim().is_empty() => name.as_str(),
        Some(other) => {
            return Err(shape_error(format!(
                "acp.defaultBackend must be a non-empty string naming one of {}, not {}",
                BACKENDS.join(", "),
                type_name(other)
            )));
        }
    };
    if !BACKENDS.contains(&backend) {
        return Err(shape_error(format!(
            "acp.defaultBackend \"{backend}\" is not a known backend; use one of {}",
            BACKENDS.join(", ")
        )));
    }
    if let Some(backends) = acp.get("backends") {
        let Some(backends) = backends.as_object() else {
            return Err(shape_error(format!(
                "acp.backends must be an object, not {}",
                type_name(backends)
            )));
        };
        for (name, profile) in backends {
            // Agent-home normalization materializes absent profiles as
            // null; that is "not configured", not a wrong-typed profile.
            if profile.is_null() {
                continue;
            }
            if !BACKENDS.contains(&name.as_str()) {
                return Err(shape_error(format!(
                    "acp.backends.{name} is not a known backend; use one of {}",
                    BACKENDS.join(", ")
                )));
            }
            if !profile.is_object() {
                return Err(shape_error(format!(
                    "acp.backends.{name} must be an object, not {}",
                    type_name(profile)
                )));
            }
        }
    }
    let (profile, label): (&Value, String) =
        if backend == "opencode" && config["acp"]["backends"]["opencode"].is_null() {
            (&config["acp"], "acp".to_owned())
        } else {
            (
                &config["acp"]["backends"][backend],
                format!("acp.backends.{backend}"),
            )
        };
    if !profile.is_object() {
        return Err(shape_error(format!(
            "acp.defaultBackend is \"{backend}\" but {label} is not configured; set {label}.command or choose another defaultBackend"
        )));
    }
    match profile.get("command") {
        Some(Value::String(command)) if !command.trim().is_empty() => {}
        Some(other) if !other.is_string() => {
            return Err(shape_error(format!(
                "{label}.command must be a string, not {}",
                type_name(other)
            )));
        }
        _ => {
            return Err(shape_error(format!(
                "acp.defaultBackend is \"{backend}\" but no launch command is configured; set {label}.command"
            )));
        }
    }
    if let Some(args) = profile.get("args")
        && !args
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string))
    {
        return Err(shape_error(format!(
            "{label}.args must be an array of strings"
        )));
    }
    Ok(warnings)
}

/// A single-agent config that `--serve` could actually run: valid shape,
/// a launchable default backend, at least one enabled connector, and the
/// credentials each enabled connector needs. `--check-config` uses this so
/// a passing check means the service can start, not merely that the JSON
/// parsed. Multi-agent gateway manifests (including Private Workspace,
/// where the workspace itself is the route) are validated by the gateway
/// loader instead and must not be passed here.
pub fn validate_single_agent_servable(
    config: &Value,
    env: &BTreeMap<String, String>,
    // `--check-config`/`--check-startup` are strict: an enabled Slack
    // connector without tokens is reported. `--serve` keeps the existing
    // degraded behavior of skipping Slack while other connectors run,
    // unless Slack is the only connector, in which case there is still
    // nothing to serve and the missing token is the error.
    strict_slack: bool,
) -> Result<Vec<String>> {
    let mut warnings = validate_config_shape(config)?;
    warnings.extend(validate_backend(config)?);
    validate_platform_sdk_support(config)
        .map_err(|error| shape_error(error.to_string()))?;
    let enabled: Vec<&str> = CONNECTORS
        .iter()
        .copied()
        .filter(|platform| config[*platform]["enabled"] == true)
        .collect();
    if enabled.is_empty() {
        return Err(shape_error(
            "no connectors are enabled, so --serve would have nothing to run; enable at least one connector (for example telegram.enabled) or, for browser chat, use a Private Workspace gateway manifest. If a configuration file was expected, check the working directory or pass --config PATH"
                .to_owned(),
        ));
    }
    for platform in &enabled {
        let section = &config[*platform];
        let require = |field: &str, hint: &str| -> Result<()> {
            if string(section, field).trim().is_empty() {
                Err(shape_error(format!(
                    "{platform}.{field} is required when {platform}.enabled is true ({hint})"
                )))
            } else {
                Ok(())
            }
        };
        match *platform {
            "telegram" => require("token", "set telegram.token or TELEGRAM_BOT_TOKEN")?,
            "mattermost" => {
                require("url", "set mattermost.url or MATTERMOST_URL")?;
                require("token", "set mattermost.token or MATTERMOST_TOKEN")?;
                let url = string(section, "url");
                if !url::Url::parse(url)
                    .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some())
                {
                    return Err(shape_error(
                        "mattermost.url must be an HTTP or HTTPS URL".to_owned(),
                    ));
                }
            }
            "slack" => {
                for name in ["SLACK_BOT_TOKEN", "SLACK_APP_TOKEN"] {
                    if env.get(name).is_none_or(|value| value.trim().is_empty()) {
                        let message = format!(
                            "Slack connector not started: {name} is missing; set both SLACK_BOT_TOKEN and SLACK_APP_TOKEN or disable slack"
                        );
                        if strict_slack || enabled.len() == 1 {
                            return Err(shape_error(message));
                        }
                        warnings.push(message);
                        break;
                    }
                }
            }
            "discord" => {
                discord_bot_token(env).map_err(|error| shape_error(error.to_string()))?;
            }
            "matrix" => {
                require("homeserver", "set matrix.homeserver")?;
                if string(section, "accessToken").trim().is_empty()
                    && string(section, "password").trim().is_empty()
                {
                    return Err(shape_error(
                        "matrix is enabled but no credentials are configured; set matrix.accessToken (or MATRIX_ACCESS_TOKEN) or matrix.userId with matrix.password"
                            .to_owned(),
                    ));
                }
                if string(section, "accessToken").trim().is_empty()
                    && string(section, "userId").trim().is_empty()
                {
                    return Err(shape_error(
                        "matrix.userId is required when logging in with matrix.password"
                            .to_owned(),
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(warnings)
}

pub fn load(input: &str, env: &BTreeMap<String, String>) -> Result<Value> {
    let supplied: Value = serde_json::from_str(input).unwrap_or_else(|_| serde_json::json!({}));
    if supplied.get("agents").is_some() {
        // Validate duplicate members before losing them to Value's map semantics.
        // Leave interpolation and defaults to each individual agent config.
        return Ok(crate::settings::parse_object(input)?);
    }
    normalize(supplied, env)
}

pub(crate) fn normalize(mut supplied: Value, env: &BTreeMap<String, String>) -> Result<Value> {
    if !supplied.is_object() {
        bail!("configuration must be an object");
    }
    if let Some(legacy) = supplied
        .get("streamTools")
        .filter(|item| item.is_array())
        .cloned()
    {
        if !supplied["toolMessages"].is_object() {
            supplied["toolMessages"] = serde_json::json!({});
        }
        if supplied["toolMessages"]["showOutputFor"].is_null() {
            supplied["toolMessages"]["showOutputFor"] = legacy;
        }
        supplied.as_object_mut().unwrap().remove("streamTools");
    }
    check_env_references(&supplied, env)?;
    substitute(&mut supplied, env);
    let mut value = defaults();
    merge(&mut value, supplied);
    validate_agent_tools(&value)?;
    crate::backend::session_defaults::SessionDefaults::read(&value["acp"])?;
    if let Some(profiles) = value["acp"]["backends"].as_object() {
        for (id, profile) in profiles {
            crate::backend::session_defaults::SessionDefaults::read(profile)?;
            if profile.get("workspaceHarnessProvider").is_some() {
                ensure!(id == "soulsteads", "Provider presets are only supported for native Harness");
                crate::backend::harness_provider::Catalog::read(profile)?;
            }
        }
    }
    if value["matrix"].is_object() {
        if !value["matrix"]["showFullPaths"].is_boolean() {
            value["matrix"]["showFullPaths"] = false.into();
        }
        if !value["matrix"]["terminalThread"].is_object() {
            value["matrix"]["terminalThread"] = defaults()["matrix"]["terminalThread"].clone();
        }
        if !["off", "always", "auto"].contains(
            &value["matrix"]["terminalThread"]["mode"]
                .as_str()
                .unwrap_or(""),
        ) {
            value["matrix"]["terminalThread"]["mode"] = "off".into();
        }
        if value["matrix"]["terminalThread"]["threshold"]
            .as_u64()
            .unwrap_or(0)
            == 0
        {
            value["matrix"]["terminalThread"]["threshold"] = 3.into();
        }
    }
    if (!value["toolMessages"].is_object() && !value["toolMessages"].is_array())
        || (!value["web"].is_object() && !value["web"].is_array())
    {
        return Ok(defaults());
    }
    if value["toolMessages"].is_object() {
        if !["off", "events", "status", "trace", "hermes"]
            .contains(&value["toolMessages"]["mode"].as_str().unwrap_or(""))
        {
            value["toolMessages"]["mode"] = "events".into();
        }
        if value["toolMessages"]["maxTraceEntries"]
            .as_u64()
            .unwrap_or(0)
            == 0
        {
            value["toolMessages"]["maxTraceEntries"] = 20.into();
        }
    }
    if value["web"].is_array() {
        return Ok(value);
    }
    let original = defaults();
    if !value["web"]["attachments"].is_object() {
        value["web"]["attachments"] = original["web"]["attachments"].clone();
    }
    let images = &mut value["web"]["attachments"];
    if !images["enabled"].is_boolean() {
        images["enabled"] = false.into();
    }
    for key in [
        "maxFileBytes",
        "maxFilesPerMessage",
        "maxWidth",
        "maxHeight",
        "maxPixels",
        "resizeMaxDimension",
    ] {
        if images[key].as_u64().unwrap_or(0) == 0 {
            images[key] = original["web"]["attachments"][key].clone();
        }
    }
    let allowed: Vec<_> = images["allowedMimeTypes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| {
            ["image/jpeg", "image/png", "image/webp"].contains(&item.as_str().unwrap_or(""))
        })
        .cloned()
        .collect();
    images["allowedMimeTypes"] = if allowed.is_empty() {
        original["web"]["attachments"]["allowedMimeTypes"].clone()
    } else {
        allowed.into()
    };
    Ok(value)
}

/// A `{env:NAME}` reference to an unset or empty variable used to
/// substitute an empty string silently, which surfaced later as a missing
/// token or an empty command with no hint which variable was absent.
/// References that feed an enabled connector, the default backend, or
/// another load-bearing setting are errors naming the variable (never its
/// value); references under disabled sections only warn, so a parked
/// connector config does not block startup.
fn check_env_references(supplied: &Value, env: &BTreeMap<String, String>) -> Result<()> {
    let mut missing: Vec<(String, String)> = Vec::new();
    collect_missing_env(supplied, env, String::new(), &mut missing);
    if missing.is_empty() {
        return Ok(());
    }
    let default_backend = supplied["acp"]["defaultBackend"]
        .as_str()
        .unwrap_or("opencode");
    let load_bearing = |path: &str| -> bool {
        let mut parts = path.split('.');
        match parts.next() {
            Some(platform) if CONNECTORS.contains(&platform) => {
                supplied[platform]["enabled"] == true
            }
            Some("acp") => match (parts.next(), parts.next()) {
                (Some("backends"), Some(profile)) => profile == default_backend,
                _ => true,
            },
            Some("agentMessaging") => supplied["agentMessaging"]["enabled"] == true,
            Some("sessionStorePath") => true,
            _ => false,
        }
    };
    let mut errors = Vec::new();
    for (path, name) in &missing {
        if load_bearing(path) {
            errors.push(format!("{path} references unset environment variable {name}"));
        } else {
            eprintln!(
                "Configuration warning: {path} references unset environment variable {name}; substituting an empty string"
            );
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Diagnostic::message(format!(
            "missing environment variable{}: {}. Set the variable (for example in .env) or remove the reference",
            if errors.len() == 1 { "" } else { "s" },
            errors.join("; ")
        )))
    }
}

fn collect_missing_env(
    value: &Value,
    env: &BTreeMap<String, String>,
    path: String,
    missing: &mut Vec<(String, String)>,
) {
    match value {
        Value::String(text) => {
            let pattern = regex::Regex::new(r"\{env:([^}]+)\}").unwrap();
            for captures in pattern.captures_iter(text) {
                let name = &captures[1];
                if env.get(name).is_none_or(|value| value.is_empty())
                    && !missing
                        .iter()
                        .any(|(seen_path, seen_name)| seen_path == &path && seen_name == name)
                {
                    missing.push((path.clone(), name.to_owned()));
                }
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                collect_missing_env(item, env, format!("{path}[{index}]"), missing);
            }
        }
        Value::Object(items) => {
            for (key, item) in items {
                let child = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                collect_missing_env(item, env, child, missing);
            }
        }
        _ => {}
    }
}

fn substitute(value: &mut Value, env: &BTreeMap<String, String>) {
    match value {
        Value::String(text) => {
            let pattern = regex::Regex::new(r"\{env:([^}]+)\}").unwrap();
            *text = pattern
                .replace_all(text, |captures: &regex::Captures<'_>| {
                    env.get(&captures[1]).cloned().unwrap_or_default()
                })
                .into_owned();
        }
        Value::Array(items) => items.iter_mut().for_each(|item| substitute(item, env)),
        Value::Object(items) => items.values_mut().for_each(|item| substitute(item, env)),
        _ => {}
    }
}

fn merge(target: &mut Value, source: Value) {
    if let (Some(target), Some(source)) = (target.as_object_mut(), source.as_object()) {
        for (key, value) in source {
            match target.get_mut(key) {
                Some(old) if old.is_object() && value.is_object() => merge(old, value.clone()),
                _ => {
                    target.insert(key.clone(), value.clone());
                }
            }
        }
    } else {
        *target = source;
    }
}

pub fn string<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}
pub fn boolean(value: &Value, key: &str) -> bool {
    value[key].as_bool().unwrap_or(false)
}
pub fn strings(value: &Value, key: &str) -> Vec<String> {
    value[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item.as_str().map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod terminal_thread_tests {
    use super::*;
    #[test]
    fn malformed_matrix_connector_does_not_panic_in_terminal_normalizer() {
        for connector in [
            serde_json::json!(false),
            serde_json::json!([]),
            serde_json::json!("invalid"),
        ] {
            let value = load(
                &serde_json::json!({"matrix":connector}).to_string(),
                &Default::default(),
            )
            .unwrap();
            assert_eq!(value["matrix"], connector);
        }
    }
    #[test]
    fn matrix_terminal_thread_defaults_to_off_with_threshold_three() {
        let value = defaults();
        assert_eq!(value["matrix"]["terminalThread"]["mode"], "off");
        assert_eq!(value["matrix"]["terminalThread"]["threshold"], 3);
    }
}

#[cfg(test)]
mod servable_tests {
    use super::*;
    use serde_json::json;

    fn normalized(input: Value) -> Value {
        normalize(input, &BTreeMap::new()).unwrap()
    }

    #[test]
    fn check_validation_rejects_unservable_single_agent_configs() {
        let telegram = json!({"enabled": true, "token": "1:fixture", "allowedUsers": ["1"]});
        for (input, expected) in [
            (json!({}), "no connectors are enabled"),
            (
                json!({"acp": {"defaultBackend": "bogus"}, "telegram": telegram.clone()}),
                "acp.defaultBackend \"bogus\" is not a known backend",
            ),
            (
                json!({"acp": {"defaultBackend": "soulsteads"}, "telegram": telegram.clone()}),
                "acp.backends.soulsteads.command",
            ),
            (
                json!({"acp": {"defaultBackend": 7}, "telegram": telegram.clone()}),
                "acp.defaultBackend must be a non-empty string",
            ),
            (
                json!({"telegram": {"enabled": true, "allowedUsers": ["1"]}}),
                "telegram.token is required",
            ),
            (
                json!({"telegram": {"enabled": "true", "token": "1:x", "allowedUsers": ["1"]}}),
                "telegram.enabled must be a boolean",
            ),
            (
                json!({"mattermost": {"enabled": true, "allowedUsers": ["1"]}}),
                "mattermost.url is required",
            ),
            (
                json!({"slack": {"enabled": true, "allowedUsers": ["1"]}}),
                "SLACK_BOT_TOKEN is missing",
            ),
        ] {
            let config = normalized(input);
            let error = validate_single_agent_servable(&config, &BTreeMap::new(), true)
                .unwrap_err()
                .to_string();
            assert!(error.contains(expected), "{error} should contain {expected}");
        }
        let config = normalized(json!({"telegram": telegram}));
        assert!(validate_single_agent_servable(&config, &BTreeMap::new(), true).is_ok());
    }

    #[test]
    fn unknown_keys_warn_instead_of_failing_for_forward_compatibility() {
        let config = normalized(json!({
            "telegrm": {"enabled": true},
            "telegram": {"enabled": true, "enable": true, "token": "1:x", "allowedUsers": ["1"]}
        }));
        let warnings =
            validate_single_agent_servable(&config, &BTreeMap::new(), true).unwrap();
        assert!(
            warnings.iter().any(|warning| warning.contains("\"telegrm\"")),
            "{warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("\"telegram.enable\"")),
            "{warnings:?}"
        );
    }

    #[test]
    fn missing_env_reference_names_the_variable_without_its_value() {
        let error = normalize(
            json!({"telegram": {"enabled": true, "token": "{env:MISSING_TG_TOKEN}", "allowedUsers": ["1"]}}),
            &BTreeMap::new(),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("telegram.token"), "{error}");
        assert!(error.contains("MISSING_TG_TOKEN"), "{error}");
        // A disabled connector's parked reference only warns.
        let config = normalize(
            json!({"telegram": {"enabled": false, "token": "{env:MISSING_TG_TOKEN}"}}),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(config["telegram"]["token"], "");
    }

    #[test]
    fn malformed_discovered_config_fails_naming_the_file() {
        let directory = tempfile::tempdir().unwrap();
        std::fs::write(
            directory.path().join(CONFIG_FILENAME),
            "{\"telegram\":",
        )
        .unwrap();
        for result in [
            Loader::default().load(directory.path(), None, &BTreeMap::new()),
            load_for_check(directory.path(), None, &BTreeMap::new()),
        ] {
            let error = result.unwrap_err().to_string();
            assert!(error.contains(CONFIG_FILENAME), "{error}");
            assert!(error.contains("valid JSON object"), "{error}");
            assert!(error.contains("no defaults were substituted"), "{error}");
        }
        // A genuinely absent discovered file still means defaults.
        std::fs::remove_file(directory.path().join(CONFIG_FILENAME)).unwrap();
        assert!(Loader::default()
            .load(directory.path(), None, &BTreeMap::new())
            .is_ok());
    }
}
