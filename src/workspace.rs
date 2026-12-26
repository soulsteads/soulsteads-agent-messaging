//! Opt-in private browser workspace. Its listener and stores are separate from the widget.

use crate::{gateway::Agent, private_journal::Disk};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub peers: Vec<NetworkPeer>,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NetworkPeer {
    pub agent: String,
    pub conversation: uuid::Uuid,
    pub backend: String,
    pub allowed_senders: Vec<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    directory: PathBuf,
    owner: String,
    origin: String,
    agents: Vec<String>,
    #[serde(default, rename = "setupOnly")]
    setup_only: bool,
    #[serde(default, rename = "backendChoices")]
    backend_choices: BTreeMap<String, Vec<String>>,
    #[cfg(unix)]
    #[serde(default, rename = "directoryChoices")]
    directory_choices: directory_choices::Catalog,
    #[serde(default, rename = "toolApprovals")]
    pub(crate) tool_approvals: bool,
    #[serde(default, rename = "browserLogin")]
    browser_login: bool,
    #[serde(default, rename = "managerLoginOrigin")]
    manager_login_origin: Option<String>,
    #[serde(
        default,
        rename = "configurationEditor",
        deserialize_with = "optional_configuration_editor"
    )]
    configuration_editor: Option<bool>,
    #[cfg(unix)]
    #[serde(default, rename = "connectorCredentialSetup")]
    connector_credential_setup: connector_enrollment::Enrollment,
    #[serde(default, rename = "telegramLiveApply")]
    telegram_live_apply: bool,
    #[serde(default, rename = "telegramCredentialWrite")]
    telegram_credential_write: bool,
    #[serde(default, rename = "agentNetwork")]
    network: NetworkConfig,
    #[serde(default, rename = "goalStatus")]
    goal_status: Option<GoalStatusConfig>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GoalStatusConfig {
    agent: String,
    workboard_origin: Option<String>,
    #[serde(default)]
    local_recovery_status: bool,
}

impl GoalStatusConfig {
    fn workboard_origin(&self) -> Option<url::Url> {
        let text = self.workboard_origin.as_ref()?;
        let origin = url::Url::parse(text).ok()?;
        (origin.origin().ascii_serialization() == *text
            && !text.contains('*')
            && (origin.scheme() == "https"
                || (origin.scheme() == "http"
                    && origin.host() == Some(url::Host::Ipv4(Ipv4Addr::LOCALHOST)))))
        .then_some(origin)
    }
}

fn optional_configuration_editor<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    bool::deserialize(deserializer).map(Some)
}

impl Config {
    #[cfg(unix)]
    pub(crate) fn check_selected_directory(
        &self, agent: &str, raw: &serde_json::Value, state_dir: &Path,
    ) -> Result<()> {
        if let Some(choice) = self.selected_directory(agent, raw) {
            ensure!(
                self.directory_choices.get(agent).is_some_and(|choices| {
                    directory_choices::valid_choices(choices, [state_dir, &self.directory])
                }) && choice.inspect().is_ok_and(|(_, usable)| usable),
                "Workspace directory choice is no longer usable; restore the approved directory or update the manifest before restarting"
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    fn selected_directory(&self, agent: &str, config: &serde_json::Value) -> Option<&directory_choices::DirectoryChoice> {
        let directory = config["acp"]["agentHome"].as_str()?;
        self.directory_choices.get(agent)?.values().find(|choice| choice.workdir() == directory)
    }

    /// Whether the active agent's global cwd is a browser-enrolled directory.
    #[cfg(unix)]
    pub fn guards_working_directory(&self, agent: &str, config: &serde_json::Value) -> bool {
        self.selected_directory(agent, config).is_some()
    }

    #[cfg(unix)]
    pub(crate) fn check_directory_commands(
        &self, agent: &str, config: &serde_json::Value, env: &BTreeMap<String, String>,
    ) -> Result<()> {
        if !self.directory_choices.contains_key(agent) {
            return Ok(());
        }
        let acp = &config["acp"];
        for id in ["opencode", "codex", "claude", "pi", "copilot", "soulsteads"] {
            let explicit = acp["backends"].get(id).filter(|profile| profile.is_object());
            if explicit.is_some_and(|profile| profile.get("agentHome").is_some()) {
                continue;
            }
            let profile = explicit.or_else(|| (id == "opencode").then_some(acp));
            let Some((profile, command)) = profile.and_then(|profile| Some((profile, profile["command"].as_str()?))) else {
                continue;
            };
            if command.is_empty() {
                continue;
            }
            let opencode_path = env.get("OPENCODE_PATH")
                .filter(|path| Path::new(path).is_file()).map(String::as_str);
            let (command, _) = crate::adapters::launch::resolve(
                id, command, crate::config::strings(profile, "args"), opencode_path,
                crate::backend::Transport::select(id, profile)?,
            )?;
            directory_choices::check_launch(&command, |key| {
                profile["env"][key].as_str().or_else(|| {
                    if id == "opencode" { env.get(key).map(String::as_str) } else { None }
                })
            })?;
        }
        Ok(())
    }

    fn manager_login_socket(&self) -> PathBuf {
        self.directory.join("manager-launch.sock")
    }

    fn validate_manager_login(&self, address: Option<SocketAddrV4>) -> Result<()> {
        let Some(origin) = &self.manager_login_origin else {
            return Ok(());
        };
        let url = url::Url::parse(origin).context("Invalid Workspace Manager login origin")?;
        ensure!(
            self.browser_login
                && address.is_some()
                && url.origin().ascii_serialization() == *origin
                && url.scheme() == "http"
                && url.host() == Some(url::Host::Ipv4(Ipv4Addr::LOCALHOST))
                && url
                    .port()
                    .is_some_and(|p| p >= 1024 && Some(p) != address.map(|a| a.port())),
            "Workspace Manager login requires a distinct direct loopback HTTP Manager origin"
        );
        #[cfg(unix)]
        std::os::unix::net::SocketAddr::from_pathname(self.manager_login_socket())
            .map_err(|_| anyhow::anyhow!("Workspace Manager login socket path is too long"))?;
        Ok(())
    }

    pub fn setup_only(&self) -> bool {
        self.setup_only
    }

    pub fn configuration_editor_required(&self) -> bool {
        self.configuration_editor == Some(true)
    }

    pub fn configuration_editor_enabled(&self) -> Result<bool> {
        Ok(self.configuration_editor != Some(false)
            && self.browser_login
            && self.listener_address()?.is_some())
    }

    pub fn telegram_live_apply_enabled(&self) -> Result<bool> {
        Ok(self.telegram_live_apply && self.configuration_editor_enabled()?)
    }

    pub fn telegram_credential_write_enabled(&self) -> Result<bool> {
        Ok(self.telegram_credential_write && self.telegram_live_apply_enabled()?)
    }

    pub fn agent_network(&self) -> &NetworkConfig {
        &self.network
    }

    fn validate_network(&self, http_port: Option<u16>, agents: &[Agent]) -> Result<()> {
        if !self.network.enabled {
            return Ok(());
        }
        ensure!(
            cfg!(feature = "agent-network"),
            "Workspace Agent Network requires the agent-network build feature"
        );
        ensure!(
            self.browser_login && http_port.is_some(),
            "Workspace Agent Network requires authenticated direct loopback"
        );
        let peers = &self.network.peers;
        ensure!(
            (2..=32).contains(&peers.len()),
            "Workspace Agent Network requires 2 to 32 peers"
        );
        let mut ids = std::collections::BTreeSet::new();
        let mut conversations = std::collections::BTreeSet::new();
        for peer in peers {
            ensure!(
                self.includes(&peer.agent)
                    && ids.insert(peer.agent.as_str())
                    && !peer.conversation.is_nil()
                    && conversations.insert(peer.conversation),
                "Workspace Agent Network peers must name distinct Workspace agents and conversations"
            );
            let agent = agents
                .iter()
                .find(|agent| agent.id == peer.agent)
                .context("Unknown Workspace Agent Network agent")?;
            ensure!(
                matches!(peer.backend.as_str(), "opencode" | "codex"),
                "Workspace Agent Network requires a configured Codex or OpenCode backend"
            );
            let acp = &agent.config["acp"];
            let backend = acp["backends"]
                .get(&peer.backend)
                .filter(|profile| profile.is_object())
                .or_else(|| (peer.backend == "opencode").then_some(acp))
                .context("Missing Workspace Agent Network backend")?;
            ensure!(
                crate::backend::Transport::select(&peer.backend, backend)?
                    == crate::backend::Transport::Acp,
                "Workspace Agent Network requires ACP transport"
            );
            ensure!(
                !backend["mcpServers"]
                    .as_array()
                    .is_some_and(|servers| servers
                        .iter()
                        .any(|server| server["name"] == "soulsteads_agents")),
                "Workspace Agent Network backend already declares its reserved MCP server"
            );
        }
        for peer in peers {
            let mut distinct = std::collections::BTreeSet::new();
            ensure!(
                peer.allowed_senders
                    .iter()
                    .all(|sender| sender != &peer.agent
                        && ids.contains(sender.as_str())
                        && distinct.insert(sender)),
                "Workspace Agent Network allowlists must contain distinct peer IDs, never the peer itself"
            );
        }
        Ok(())
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(crate) fn owner(&self) -> &str {
        &self.owner
    }

    pub fn includes(&self, id: &str) -> bool {
        self.agents.iter().any(|agent| agent == id)
    }

    fn approved_backend_choices(&self, agent: &str) -> &[String] {
        self.backend_choices
            .get(agent)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn approves_backend(&self, agent: &str, backend: &str) -> bool {
        self.approved_backend_choices(agent)
            .iter()
            .any(|id| id == backend)
    }

    fn goal_status(&self, agent: &str) -> Option<&GoalStatusConfig> {
        self.goal_status
            .as_ref()
            .filter(|config| config.agent == agent)
    }

    fn listener_address(&self) -> Result<Option<SocketAddrV4>> {
        let url = url::Url::parse(&self.origin)
            .ok()
            .filter(|url| {
                !self.origin.contains('*') && url.origin().ascii_serialization() == self.origin
            })
            .context(
                "privateWorkspace.origin must be an exact HTTPS origin or http://127.0.0.1:PORT",
            )?;
        let address = match url.scheme() {
            "https" => None,
            "http" => {
                let port = url.port();
                ensure!(
                    url.host() == Some(url::Host::Ipv4(Ipv4Addr::LOCALHOST))
                        && port.is_some_and(|port| port >= 1024),
                    "Private workspace HTTP requires http://127.0.0.1:PORT with a port of 1024 or higher"
                );
                ensure!(
                    self.browser_login,
                    "Private workspace HTTP requires browserLogin: true"
                );
                Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port.unwrap()))
            }
            _ => anyhow::bail!(
                "privateWorkspace.origin must be an exact HTTPS origin or http://127.0.0.1:PORT"
            ),
        };
        self.validate_manager_login(address)?;
        validate_private_directory(&self.directory)?;
        #[cfg(unix)]
        if address.is_none() {
            std::os::unix::net::SocketAddr::from_pathname(self.socket_path()).map_err(|_| {
                anyhow::anyhow!(
                    "Workspace socket path is too long; use a shorter privateWorkspace.directory"
                )
            })?;
        }
        Ok(address)
    }

    #[cfg(unix)]
    fn socket_path(&self) -> PathBuf {
        self.directory.join("workspace.sock")
    }

    /// Return the reserved loopback port, if any, after validating the manifest.
    pub(crate) fn validate(&self, state_dir: &Path, agents: &[Agent]) -> Result<Option<u16>> {
        let http_port = self.listener_address()?.map(|address| address.port());
        self.validate_network(http_port, agents)?;
        ensure!(
            !self.configuration_editor_required() || (http_port.is_some() && self.browser_login),
            "The configuration editor requires loopback HTTP and browserLogin"
        );
        ensure!(
            !self.directory.starts_with(state_dir) && !state_dir.starts_with(&self.directory),
            "privateWorkspace.directory must be separate from stateDir"
        );
        ensure!(
            !self.owner.is_empty()
                && self.owner.len() <= 128
                && self
                    .owner
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.@-".contains(&b)),
            "privateWorkspace.owner must be an exact, nonempty username"
        );

        // A setup-only listener is explicit and has no Bridge or connector
        // bindings. Normal manifests still require at least one agent.
        if self.setup_only {
            ensure!(
                self.agents.is_empty() && agents.is_empty()
                    && self.browser_login && http_port.is_some()
                    && self.configuration_editor == Some(true)
                    && !self.tool_approvals && self.manager_login_origin.is_none()
                    && !self.telegram_live_apply && !self.telegram_credential_write
                    && !self.network.enabled && self.network.peers.is_empty()
                    && self.backend_choices.is_empty() && self.goal_status.is_none(),
                "setupOnly requires an authenticated direct-loopback Workspace with no agents, connectors or integration grants"
            );
            #[cfg(unix)]
            ensure!(self.directory_choices.is_empty(), "setupOnly cannot enroll agent directories");
            #[cfg(unix)]
            ensure!(self.connector_credential_setup.is_empty(), "setupOnly cannot enroll connector credentials");

            return Ok(http_port);
        }
        ensure!(
            !self.agents.is_empty()
                && self.agents.len() <= 32
                && self
                    .agents
                    .iter()
                    .enumerate()
                    .all(|(index, id)| !self.agents[..index].contains(id)
                        && agents.iter().any(|agent| &agent.id == id)),
            "privateWorkspace.agents must list distinct configured gateway agents"
        );
        #[cfg(unix)]
        if !self.connector_credential_setup.is_empty() {
            ensure!(
                self.configuration_editor_enabled()? && self.browser_login && http_port.is_some(),
                "Connector credential setup requires the authenticated direct-loopback configuration editor"
            );
            for (id, connectors) in &self.connector_credential_setup {
                ensure!(
                    self.includes(id) && agents.iter().any(|agent| &agent.id == id && agent.home_link.is_none())
                        && !self.network.peers.iter().any(|peer| &peer.agent == id)
                        && !connectors.is_empty()
                        && connectors.iter().enumerate().all(|(index, connector)|
                            connector_enrollment::supported(connector) && !connectors[..index].contains(connector)),
                    "Connector credential setup requires distinct supported connector IDs for a direct Workspace agent"
                );
            }
        }
        for agent in agents.iter().filter(|agent| self.includes(&agent.id)) {
            let allowed = crate::config::strings(&agent.config["web"], "allowedUsers");
            let denied = crate::config::strings(&agent.config["web"], "ignoreUsers");
            ensure!(
                (allowed.is_empty() || allowed.contains(&self.owner))
                    && !denied.contains(&self.owner),
                "Workspace owner must meet the selected agent's Web admission settings"
            );
        }
        #[cfg(unix)]
        if !self.directory_choices.is_empty() {
            ensure!(
                self.browser_login && http_port.is_some()
                    && self.directory_choices.values().map(BTreeMap::len).sum::<usize>() <= 64,
                "Workspace directory choices require authenticated direct loopback and at most 64 choices"
            );
            for (id, choices) in &self.directory_choices {
                ensure!(
                    self.includes(id) && agents.iter().any(|agent| &agent.id == id && agent.home_link.is_none())
                        && !(self.network.enabled && self.network.peers.iter().any(|peer| &peer.agent == id)),
                    "Workspace directory choices require a non-linked Workspace agent outside enabled Agent Network peers"
                );
                ensure!(
                    directory_choices::valid_choices(choices, [state_dir, &self.directory]),
                    "Invalid Workspace directory choices: use unique absolute paths outside gateway state"
                );
            }
        }
        if !self.backend_choices.is_empty() {
            ensure!(
                self.browser_login && http_port.is_some() && !self.network.enabled,
                "Workspace backend choices require authenticated direct loopback without Agent Network"
            );
            for (id, choices) in &self.backend_choices {
                let agent = agents
                    .iter()
                    .find(|agent| &agent.id == id && self.includes(id))
                    .context("Workspace backend choices must name an enabled agent")?;
                ensure!(
                    agent.home_link.is_none()
                        && self.goal_status(id).is_none()
                        && agent.config["agentMessaging"]["enabled"] != true,
                    "Workspace backend choices require a direct agent without linked Home, goal status or peer enrollment"
                );
                ensure!(
                    !choices.is_empty()
                        && choices.len() <= 6
                        && choices.iter().enumerate().all(|(index, backend)| {
                            matches!(
                                backend.as_str(),
                                "opencode" | "codex" | "claude" | "pi" | "copilot" | "soulsteads"
                            ) && !choices[..index].contains(backend)
                                && (agent.config["acp"]["backends"][backend].is_object()
                                    || backend == "opencode")
                        }),
                    "Workspace backend choices must list distinct configured backend IDs"
                );
            }
        }
        if let Some(goal) = &self.goal_status {
            let agent = agents
                .iter()
                .find(|agent| agent.id == goal.agent && self.includes(&agent.id))
                .context(
                    "privateWorkspace.goalStatus.agent must identify an enabled Workspace agent",
                )?;
            let acp = &agent.config["acp"];
            let backend = &acp["backends"]["soulsteads"];
            ensure!(
                agent.home_link.is_none()
                    && acp["defaultBackend"] == "soulsteads"
                    && backend["command"]
                        .as_str()
                        .is_some_and(|command| !command.is_empty())
                    && crate::backend::Transport::select("soulsteads", backend)?
                        == crate::backend::Transport::Acp,
                "privateWorkspace.goalStatus requires a configured soulsteads ACP agent"
            );
            ensure!(
                goal.workboard_origin.is_none() || goal.workboard_origin().is_some(),
                "privateWorkspace.goalStatus.workboardOrigin must be an exact HTTPS or loopback HTTP origin"
            );
            #[cfg(unix)]
            if goal.local_recovery_status {
                ensure!(
                    recovery::LocalHarness::from_backend(backend).is_some(),
                    "privateWorkspace.goalStatus.localRecoveryStatus requires a trusted direct native Harness installation with explicit config, home and agentHome"
                );
            }
        }
        Ok(http_port)
    }

    /// Requires only verifier metadata; preflight never opens the verifier or journal.
    /// Check the same verifier as Workspace::bind without opening a listener
    /// or reading/recovering the conversation journal.
    #[cfg(unix)]
    pub fn check_startup_login_readiness(&self) -> Result<()> {
        if self.browser_login {
            let disk = Disk::open(&self.directory, login::VERIFIER_FILE, login::VERIFIER_LIMIT)?;
            let login = login::Login::load(&disk)?;
            if self.setup_only {
                ensure!(
                    matches!(login.owner_mode(), owner::Mode::Enrollment | owner::Mode::Account),
                    "Issue a one-time owner enrollment code while the setup-only Workspace is stopped"
                );
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    pub fn check_login_readiness(&self) -> Result<()> {
        if self.browser_login {
            login::check_verifier_metadata(&self.directory)?;
        }
        Ok(())
    }
}

pub(crate) fn validate_private_directory(path: &Path) -> Result<()> {
    Disk::validate_directory(path)?;
    validate_private_ancestry(path)
}

pub(crate) fn validate_private_ancestry(path: &Path) -> Result<()> {
    #[cfg(not(unix))]
    let _ = path;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and does not change process state.
        let uid = unsafe { libc::geteuid() };
        // Under a root-owned sticky directory, untrusted users cannot replace
        // the next component, which must itself have a trusted owner.
        let parents: Vec<_> = path.ancestors().skip(1).collect();
        for parent in parents.into_iter().rev() {
            let m = std::fs::symlink_metadata(parent)?;
            ensure!(
                m.is_dir()
                    && (m.uid() == uid || m.uid() == 0)
                    && (m.mode() & 0o022 == 0 || m.uid() == 0 && m.mode() & 0o1000 != 0),
                "Workspace state directory ancestry must be controlled by root or the service user"
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
mod browser_launch;
#[cfg(unix)]
mod configuration;
#[cfg(unix)]
mod configuration_fields;
#[cfg(unix)]
mod connector_enrollment;
#[cfg(unix)]
mod setup_web;
#[cfg(unix)]
pub(crate) mod directory_choices;
#[cfg(unix)]
pub use configuration::{ConfigurationEditor, OfflineChange, configure_offline, configure_offline_reviewed, parse_setup_details, replace_generated_model_offline_reviewed};
#[cfg(unix)]
mod login;
#[cfg(unix)]
mod owner;
#[cfg(unix)]
pub use owner::issue_enrollment;
#[cfg(unix)]
pub(crate) mod recovery;
#[cfg(unix)]
pub use login::issue_access_key;
#[cfg(unix)]
mod server;
#[cfg(unix)]
pub use server::Workspace;

#[cfg(unix)]
pub mod setup;

#[cfg(test)]
mod goal_status_tests {
    use super::*;

    #[test]
    fn workboard_links_require_an_explicit_canonical_origin() {
        for origin in ["https://workboard.example.org", "http://127.0.0.1:4242"] {
            let config = GoalStatusConfig {
                agent: "build".into(),
                workboard_origin: Some(origin.into()),
                local_recovery_status: false,
            };
            assert!(config.workboard_origin().is_some());
        }
        for origin in [
            "https://workboard.example.org/",
            "https://workboard.example.org/?issue=QA-1",
            "https://operator@workboard.example.org",
            "https://*.example.org",
            "http://workboard.example.org",
            "data:text/plain,https://workboard.example.org",
        ] {
            let config = GoalStatusConfig {
                agent: "build".into(),
                workboard_origin: Some(origin.into()),
                local_recovery_status: false,
            };
            assert!(config.workboard_origin().is_none(), "{origin}");
        }
    }
}
