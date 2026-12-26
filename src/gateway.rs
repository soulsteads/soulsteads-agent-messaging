//! Local configuration for a set of independently bound agents.
pub use crate::home_link::HomeLink;
use crate::{config, private_journal::Disk};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

pub const PLATFORMS: [&str; 7] = [
    "telegram",
    "matrix",
    "mattermost",
    "web",
    "slack",
    "discord",
    "whatsapp",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    state_dir: PathBuf,
    agents: Vec<AgentConfig>,
    private_workspace: Option<crate::workspace::Config>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AgentConfig {
    id: String,
    config: Value,
    home_link: Option<HomeLink>,
}

pub struct Agent {
    pub id: String,
    pub config: Value,
    pub state: PathBuf,
    pub home_link: Option<HomeLink>,
}

pub struct Gateway {
    pub state: PathBuf,
    pub agents: Vec<Agent>,
    pub workspace: Option<crate::workspace::Config>,
}

impl Gateway {
    pub fn load(value: Value, environment: &BTreeMap<String, String>) -> Result<Self> {
        let Manifest { state_dir, agents, private_workspace } = serde_json::from_value(value).map_err(|_| {
            anyhow::anyhow!("Expected stateDir, an agents list of {{id, config, homeLink?}} entries, and optional privateWorkspace")
        })?;
        ensure!(
            !agents.is_empty() || private_workspace.as_ref().is_some_and(|workspace| workspace.setup_only()),
            "agents must not be empty"
        );
        if private_workspace.is_some() {
            crate::workspace::validate_private_directory(&state_dir)?;
        } else {
            Disk::validate_directory(&state_dir).context(
                "stateDir must be an existing, owned, non-symlink directory with mode 0700",
            )?;
        }
        let mut ids = BTreeSet::new();
        let mut telegram_bots = BTreeSet::new();
        let mut matrix_tokens = BTreeSet::new();
        let mut mattermost_tokens = BTreeSet::new();
        let mut socket_tokens = BTreeSet::new();
        let mut whatsapp_enabled = false;
        let mut result = Vec::with_capacity(agents.len());
        #[cfg(unix)]
        let launch_environment = agent_environment(environment);
        for AgentConfig {
            id,
            config,
            home_link,
        } in agents
        {
            ensure!(
                valid_id(&id),
                "Invalid agent ID: use 1–64 lowercase ASCII letters, digits, or hyphens, starting with a letter or digit"
            );
            ensure!(ids.insert(id.clone()), "Duplicate agent ID: {id}");
            let state = state_dir.join(&id);
            #[cfg(unix)]
            if let Some(workspace) = &private_workspace {
                workspace.check_selected_directory(&id, &config, &state_dir)?;
            }
            let config = prepare_agent(
                config,
                &state,
                environment,
                private_workspace
                    .as_ref()
                    .is_some_and(|workspace| workspace.includes(&id)),
            )?;
            #[cfg(unix)]
            if let Some(workspace) = &private_workspace {
                workspace.check_directory_commands(&id, &config, &launch_environment)?;
            }
            if let Some(link) = &home_link {
                link.validate()?;
                let workspace = private_workspace
                    .as_ref()
                    .filter(|workspace| workspace.includes(&id) && workspace.owner() == link.owner)
                    .context("homeLink requires its exact Private Workspace owner")?;
                ensure!(
                    !PLATFORMS
                        .iter()
                        .any(|platform| config[*platform]["enabled"] == true)
                        && config["agentMessaging"]["tools"]["enabled"] != true,
                    "homeLink requires a Workspace-only agent"
                );
                let acp = &config["acp"];
                let codex = &acp["backends"]["codex"];
                let home = codex.get("agentHome").unwrap_or(&acp["agentHome"]);
                ensure!(
                    acp["defaultBackend"] == "codex"
                        && codex["command"] == "builtin:codex"
                        && codex["args"].as_array().is_some_and(Vec::is_empty)
                        && codex.get("transport").is_none_or(|value| value == "acp")
                        && codex.get("env").is_none()
                        && codex
                            .get("mcpServers")
                            .is_none_or(|value| value.as_array().is_some_and(Vec::is_empty))
                        && home.as_str().is_some_and(|path| !path.is_empty()),
                    "homeLink requires built-in Codex, a configured ACP agent home, and Home-managed settings"
                );
                link.validate_scope(
                    Path::new(home.as_str().unwrap()),
                    [&state_dir, workspace.directory()],
                )?;
            }
            if config["telegram"]["enabled"] == true {
                let token = config::string(&config["telegram"], "token");
                let Some((bot, suffix)) = token.split_once(':') else {
                    bail!("telegram.token must be a bot token");
                };
                let bot = bot.parse::<u64>().ok().filter(|id| *id > 0);
                ensure!(
                    bot.is_some() && !suffix.is_empty() && token.trim() == token,
                    "telegram.token must be a bot token"
                );
                ensure!(telegram_bots.insert(bot), "Duplicate Telegram bot");
            }
            if config["matrix"]["enabled"] == true {
                let token = config::string(&config["matrix"], "accessToken");
                ensure!(
                    !token.trim().is_empty(),
                    "matrix.accessToken is required in a gateway manifest"
                );
                ensure!(
                    matrix_tokens.insert(token.to_owned()),
                    "Duplicate Matrix access token"
                );
                ensure!(
                    cfg!(feature = "matrix-encryption")
                        || config["matrix"]["encryption"]["enabled"] != true,
                    "Matrix encryption requires the matrix-encryption build feature"
                );
            }
            if config["mattermost"]["enabled"] == true {
                let settings = &config["mattermost"];
                let token = config::string(settings, "token");
                ensure!(!token.trim().is_empty(), "mattermost.token is required");
                ensure!(
                    url::Url::parse(config::string(settings, "url")).is_ok_and(|url| {
                        matches!(url.scheme(), "http" | "https") && url.host().is_some()
                    }),
                    "mattermost.url must be an HTTP or HTTPS URL"
                );
                ensure!(
                    mattermost_tokens.insert(token.to_owned()),
                    "Duplicate Mattermost token"
                );
            }
            for (platform, fields) in [
                ("slack", &["botToken", "appToken"][..]),
                ("discord", &["botToken"][..]),
            ] {
                if config[platform]["enabled"] != true {
                    continue;
                }
                for &field in fields {
                    let token = config::string(&config[platform], field);
                    ensure!(
                        !token.is_empty()
                            && token.len() <= 4096
                            && !token.chars().any(|c| c.is_whitespace() || c.is_control()),
                        "{platform}.{field} is required for an enabled gateway binding"
                    );
                    ensure!(
                        socket_tokens.insert((platform, field, token.to_owned())),
                        "Duplicate {platform}.{field} in gateway bindings"
                    );
                }
            }
            if config["whatsapp"]["enabled"] == true {
                ensure!(!whatsapp_enabled, "A gateway supports one WhatsApp binding");
                whatsapp_enabled = true;
            }
            result.push(Agent {
                id,
                config,
                state,
                home_link,
            });
        }
        check_home_accounts(&result, environment, &state_dir)?;
        if let Some(workspace) = &private_workspace {
            workspace.validate(&state_dir, &result)?;
        }
        // Provider enrollment is an invariant of the *resulting* manifest.
        // Both startup and browser configuration saves use this validator:
        // a dedicated enrolled agent must not acquire chat connector or Agent
        // Network access while retaining its Workspace-only provider choices.
        for agent in &result {
            if agent.config["acp"]["backends"]["soulsteads"].get(crate::backend::harness_generated::FIELD).is_some() {
                let workspace = private_workspace.as_ref().filter(|workspace| workspace.includes(&agent.id))
                    .context("Generated native Harness requires a dedicated Workspace agent")?;
                let network = workspace.agent_network();
                ensure!(agent.home_link.is_none()
                    && agent.config["agentMessaging"]["tools"]["enabled"] != true
                    && !(network.enabled && network.peers.iter().any(|peer| peer.agent == agent.id)),
                    "Generated native Harness does not grant linked profiles or agent collaboration tools");
            }
            if agent.config["acp"]["backends"]["soulsteads"]
                .get("workspaceHarnessProvider")
                .is_some()
            {
                let workspace = private_workspace
                    .as_ref()
                    .filter(|workspace| workspace.includes(&agent.id))
                    .context("Native Harness provider presets require a dedicated Workspace agent")?;
                let network = workspace.agent_network();
                ensure!(
                    agent.home_link.is_none()
                        && !PLATFORMS.iter().any(|platform| agent.config[*platform]["enabled"] == true)
                        && agent.config["agentMessaging"]["tools"]["enabled"] != true
                        && !(network.enabled && network.peers.iter().any(|peer| peer.agent == agent.id)),
                    "Native Harness provider presets require a Workspace-only, non-linked agent"
                );
            }
        }
        Ok(Self {
            state: state_dir,
            agents: result,
            workspace: private_workspace,
        })
    }
}

fn check_home_accounts(
    agents: &[Agent],
    environment: &BTreeMap<String, String>,
    state: &Path,
) -> Result<()> {
    let mut linked = Vec::<PathBuf>::new();
    for link in agents.iter().filter_map(|agent| agent.home_link.as_ref()) {
        let account = canonical_or_literal(&link.codex_home);
        ensure!(
            !overlap(&account, state) && linked.iter().all(|other| !overlap(&account, other)),
            "Each homeLink requires a dedicated Codex account and native state directory"
        );
        linked.push(account);
    }
    if linked.is_empty() {
        return Ok(());
    }
    let direct_default = environment
        .get("CODEX_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            environment
                .get("HOME")
                .map(|home| Path::new(home).join(".codex"))
        });
    let direct_accounts = direct_default.into_iter().chain(
        agents
            .iter()
            .filter(|agent| agent.home_link.is_none())
            .filter_map(|agent| {
                agent.config["acp"]["backends"]["codex"]["env"]["CODEX_HOME"].as_str()
            })
            .map(PathBuf::from),
    );
    for path in direct_accounts {
        let path = canonical_or_literal(&path);
        ensure!(
            linked.iter().all(|account| !overlap(account, &path)),
            "homeLink.codexHome must be separate from direct Codex state"
        );
    }
    Ok(())
}

fn canonical_or_literal(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

fn overlap(first: &Path, second: &Path) -> bool {
    first.starts_with(second) || second.starts_with(first)
}

fn prepare_agent(
    input: Value,
    state: &Path,
    environment: &BTreeMap<String, String>,
    private_workspace: bool,
) -> Result<Value> {
    if private_workspace {
        crate::workspace::validate_private_directory(state)?;
    } else {
        Disk::validate_directory(state).context(
            "Each agent state directory must exist, be owned, non-symlink and have mode 0700",
        )?;
    }
    let fields = input
        .as_object()
        .context("An agent config must be an object")?;
    for field in [
        "agents",
        "stateDir",
        "sessionStorePath",
        "agentMessaging",
        "privateWorkspace",
    ] {
        ensure!(
            !fields.contains_key(field),
            "{field} is not supported in a gateway agent config"
        );
    }
    ensure!(
        fields.get("acp").is_none_or(Value::is_object),
        "acp must be an object"
    );
    for &platform in &PLATFORMS {
        if let Some(section) = fields.get(platform) {
            ensure!(section.is_object(), "{platform} must be an object");
            ensure!(
                section.get("enabled").is_none_or(Value::is_boolean),
                "{platform}.enabled must be a boolean"
            );
        }
    }
    ensure!(
        input["sessionPicker"]["enabled"] != true,
        "sessionPicker is not supported in a gateway manifest"
    );
    ensure!(
        input.pointer("/mattermost/turnReceiptDir").is_none(),
        "mattermost.turnReceiptDir is not supported in a gateway manifest"
    );
    ensure!(
        input.pointer("/mattermost/nativeControls").is_none(),
        "mattermost.nativeControls is not supported in a gateway manifest"
    );
    ensure!(
        input.pointer("/telegram/skillReviews").is_none(),
        "telegram.skillReviews is not supported in a gateway manifest"
    );
    let custom_whatsapp_path = input.pointer("/whatsapp/authFolder").is_some();
    let mut config = config::normalize(input, environment)
        .map_err(|_| anyhow::anyhow!("Invalid agent settings"))?;
    config::reject_legacy_web(&config)?;
    ensure!(
        private_workspace || PLATFORMS.iter().any(|p| config[*p]["enabled"] == true),
        "No connectors enabled for agent"
    );
    config::validate_platform_sdk_support(&config)?;
    config::validate_connector_access(&config, &BTreeMap::new())?;
    crate::runtime::normalize_agent_homes(&mut config, environment)
        .map_err(|_| anyhow::anyhow!("Invalid ACP agent home"))?;
    validate_state_entry(&state.join("sessions.json"), false)?;
    validate_state_entry(&state.join("sessions"), true)?;
    if config["matrix"]["enabled"] == true {
        validate_state_entry(&state.join("matrix"), true)?;
    }
    if config["whatsapp"]["enabled"] == true {
        ensure!(
            !custom_whatsapp_path,
            "Gateway WhatsApp uses its agent state directory; do not set whatsapp.authFolder"
        );
        config["whatsapp"]["authFolder"] = serde_json::to_value(whatsapp_state(state, false)?)?;
    }
    config["sessionStorePath"] = serde_json::to_value(state.join("sessions.json"))?;
    Ok(config)
}

fn valid_id(id: &str) -> bool {
    let alphanumeric = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    id.len() <= 64
        && id.bytes().next().is_some_and(alphanumeric)
        && id.bytes().all(|b| alphanumeric(b) || b == b'-')
}

fn validate_state_entry(path: &Path, directory: bool) -> Result<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => bail!("Cannot inspect an agent state entry"),
    };
    if directory {
        ensure!(
            metadata.is_dir(),
            "Agent state directories must not be symlinks or files"
        );
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            ensure!(
                metadata.nlink() == 1,
                "Agent session store must not be hardlinked"
            );
        }
        ensure!(
            metadata.is_file(),
            "Agent session store must be a regular non-symlink file"
        );
    }
    Ok(())
}

/// Validate the derived gateway-only WhatsApp store. Check mode creates nothing.
pub fn whatsapp_state(state: &Path, create: bool) -> Result<PathBuf> {
    Disk::validate_directory(state)?;
    let directory = state.join("whatsapp");
    if create {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error).context("Cannot create private WhatsApp state"),
        }
    }
    validate_state_entry(&directory, true)?;
    match fs::symlink_metadata(&directory) {
        Ok(_) => {
            Disk::validate_directory(&directory)
                .context("WhatsApp state must be an owned directory with mode 0700")?;
            for file in [
                "whatsapp.db",
                "whatsapp.db-shm",
                "whatsapp.db-wal",
                "whatsapp.db-journal",
                "pairing-qr.svg",
            ] {
                validate_state_entry(&directory.join(file), false)?;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !create => {}
        Err(error) => return Err(error).context("Cannot inspect private WhatsApp state"),
    }
    Ok(directory)
}

/// Connector credentials are resolved from explicit settings, not applied as
/// global runtime overrides or inherited by all children.
pub fn agent_environment(environment: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    ["HOME", "PATH", "SESSION_RETENTION_MINS"]
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), environment.get(key)?.clone())))
        .collect()
}
