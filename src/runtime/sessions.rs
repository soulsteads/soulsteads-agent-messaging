//! Backend launch and binding lifecycle for a bridge-owned conversation.

use super::{
    Attachment, Bridge, Conversation, Event, SessionOpen, Sink, history_message, session_dir,
};
use crate::{
    backend::{Client, Options, Transport},
    config::{string, strings},
    store::Entry,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) const CHAT_BACKENDS: [&str; 6] =
    ["opencode", "codex", "claude", "pi", "copilot", "soulsteads"];

#[derive(Clone, Copy, Debug)]
pub(super) enum BackendSwitchIssue {
    Usage,
    Unsupported,
    Unconfigured,
    SoulsteadsUnconfigured,
    LauncherUnavailable,
    PiPathUnavailable,
}

impl BackendSwitchIssue {
    pub(super) fn status(self) -> &'static str {
        match self {
            Self::Usage | Self::Unsupported => "unsupported",
            Self::Unconfigured | Self::SoulsteadsUnconfigured => "not configured",
            Self::LauncherUnavailable => "launcher unavailable",
            Self::PiPathUnavailable => "configured Pi executable unavailable",
        }
    }
}

impl std::fmt::Display for BackendSwitchIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Usage => "Usage: /backend [name|status|list]",
            Self::Unsupported => "Unknown backend. Use /backend list to see supported choices.",
            Self::Unconfigured => "This backend has no launcher configured. Use /backend list to check choices.",
            Self::SoulsteadsUnconfigured => "Soulsteads is not configured. Set acp.backends.soulsteads.command and args for a Soulsteads ACP launcher before switching.",
            Self::LauncherUnavailable => "The configured backend launcher is unavailable. Check the service's backend command and launch settings.",
            Self::PiPathUnavailable => "The configured Pi executable is unavailable. Set acp.backends.pi.env.PI_PATH to an executable absolute path accessible to the gateway service user.",
        })
    }
}

impl std::error::Error for BackendSwitchIssue {}

/// Delivery failed after the backend command reached its response boundary.
/// A selection acknowledgement is only sent after the new binding is saved.
#[derive(Clone, Copy, Debug)]
pub(super) enum BackendReplyDelivery {
    Status,
    Selected,
}

impl std::fmt::Display for BackendReplyDelivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Status => "Backend status response delivery failed",
            Self::Selected => "Backend selection acknowledgement delivery failed after commit",
        })
    }
}

impl std::error::Error for BackendReplyDelivery {}

#[derive(Debug)]
pub(super) enum StoredBackendMismatch {
    Identity,
    Workspace,
    Both,
}

impl StoredBackendMismatch {
    fn compare(stored: &Entry, directory: &Path, identity: &str) -> Option<Self> {
        match (stored.backend_id != identity, stored.cwd != directory.to_string_lossy()) {
            (true, false) => Some(Self::Identity),
            (false, true) => Some(Self::Workspace),
            (true, true) => Some(Self::Both),
            (false, false) => None,
        }
    }

    // Do not expose paths, launcher arguments, identity values, or provider details.
    pub(super) fn guidance(&self) -> &'static str {
        match self {
            Self::Identity => "The saved session's backend identity no longer matches the configured backend. Ask the operator to check the original backend ID, launcher settings, linked Agent Home, or provider preset, as applicable.",
            Self::Workspace => "The saved session's workspace no longer matches the configured workspace. Ask the operator to restore the original workspace or linked Agent Home.",
            Self::Both => "Both the saved backend identity and workspace no longer match. Ask the operator to restore the original backend settings and workspace.",
        }
    }
}

impl std::fmt::Display for StoredBackendMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Identity => "Stored backend identity differs; history preserved",
            Self::Workspace => "Stored workspace differs; history preserved",
            Self::Both => "Stored backend identity and workspace differ; history preserved",
        })
    }
}

impl std::error::Error for StoredBackendMismatch {}

/// A negative check only; success does not establish that a launcher can run.
fn absolute_path_unavailable(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    match std::fs::metadata(path) {
        Ok(metadata) => !metadata.is_file(),
        Err(error) => matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        ),
    }
}

impl Bridge {
    pub(super) async fn open(
        &self,
        platform: &str,
        context: &str,
        backend: &str,
        state: &mut Conversation,
    ) -> Result<Client> {
        if state.backend == backend
            && let Some(client) = &state.client
        {
            return Ok(client.clone());
        }
        let stored = self.store.get(platform, context, backend)?;
        self.open_session(
            platform,
            context,
            backend,
            state,
            SessionOpen::Ensure(stored),
        )
        .await
    }

    pub(super) async fn open_session(
        &self,
        platform: &str,
        context: &str,
        backend: &str,
        state: &mut Conversation,
        operation: SessionOpen,
    ) -> Result<Client> {
        self.open_session_scoped(platform, context, backend, state, operation, false)
            .await
    }

    pub(super) async fn open_session_scoped(
        &self,
        platform: &str,
        context: &str,
        backend: &str,
        state: &mut Conversation,
        operation: SessionOpen,
        goal_status: bool,
    ) -> Result<Client> {
        let (stored, resume_only, allow_missing_pi) = match operation {
            SessionOpen::Ensure(stored) => (stored, false, false),
            SessionOpen::Select(stored) => (stored, false, backend == "pi"),
            SessionOpen::Resume(stored) => (Some(stored), true, false),
        };
        let configured_home = self.agent_home(backend)?;
        let directory = configured_home.clone().unwrap_or_else(|| {
            stored
                .as_ref()
                .map(|entry| PathBuf::from(&entry.cwd))
                .unwrap_or_else(|| session_dir(&self.workspace, platform, context))
        });
        let identity = self.backend_identity(backend)?;
        if let Some(stored) = &stored
            && (resume_only
                || configured_home.is_some()
                || stored.backend_id.contains(";agent-home:"))
            && let Some(mismatch) = StoredBackendMismatch::compare(stored, &directory, &identity)
        {
            return Err(mismatch.into());
        }
        let profile = if configured_home.is_none() && backend == "opencode" {
            self.backend_config(backend)?["profileDir"]
                .as_str()
                .filter(|profile| !profile.is_empty())
        } else {
            None
        };
        let applied = profile
            .map(|profile| crate::profile::apply(profile, &directory))
            .transpose()?;
        let directory = if let Some(applied) = &applied {
            applied.verify()?;
            applied.directory.clone()
        } else if configured_home.is_some() {
            directory
        } else {
            std::fs::create_dir_all(&directory)?;
            std::fs::canonicalize(directory)?
        };
        #[cfg(feature = "agent-network")]
        let tool_session = if self.agent_tool_owner(platform, context, backend) {
            let bridge = self.agent_tools.get().context(
                "agentMessaging.tools is enabled but Bridge::prepare_agent_tools was not called",
            )?;
            Some(crate::delivery::agent_tools::AgentToolSession::start(bridge.clone()).await?)
        } else {
            None
        };
        #[cfg(feature = "agent-network")]
        let extra = if let Some(session) = &tool_session {
            let config = self.backend_config(backend)?;
            let servers = config["mcpServers"].as_array().cloned().unwrap_or_default();
            if servers
                .iter()
                .any(|server| server["name"] == "soulsteads_agents")
            {
                bail!("Backend already declares reserved MCP server soulsteads_agents");
            }
            Some(session.registration())
        } else {
            None
        };
        #[cfg(not(feature = "agent-network"))]
        let extra = None;
        let (client, identity) = self
            .launch_with_extra(backend, &directory, extra, goal_status)
            .await?;
        let publication = async {
            if let Some(applied) = &applied {
                applied.verify()?;
            }
            let session = if let Some(stored) = stored {
                if let Some(mismatch) = StoredBackendMismatch::compare(&stored, &directory, &identity) {
                    return Err(mismatch.into());
                }
                match client.load_session(&stored.session_id, true).await {
                    Ok(_) => stored.session_id,
                    // Pi may return a session ID before writing a history file.
                    // Only an explicit switch may replace an unresolvable link.
                    Err(error)
                        if allow_missing_pi && error.is::<crate::adapters::PiSessionMissing>() =>
                    {
                        self.new_configured_session(&client, backend).await?
                    }
                    Err(error) => return Err(error),
                }
            } else {
                self.new_configured_session(&client, backend).await?
            };
            if let Some(applied) = &applied {
                applied.verify()?;
            }
            if !resume_only {
                let entry = Entry {
                    connector: platform.into(),
                    thread_id: context.into(),
                    session_id: session,
                    cwd: directory.to_string_lossy().into(),
                    backend_id: identity,
                    updated_at: chrono::Utc::now().to_rfc3339(),
                    backend: backend.into(),
                };
                self.store.set(entry, true)?;
            }
            Result::<()>::Ok(())
        }
        .await;
        if let Err(error) = publication {
            let _ = client.shutdown().await;
            return Err(error);
        }
        state.handoff = Default::default();
        Self::activate_session(platform, backend, state, &client).await;
        #[cfg(feature = "agent-network")]
        {
            state.agent_tools = tool_session;
        }
        Ok(client)
    }

    pub(super) async fn activate_session(
        platform: &str,
        backend: &str,
        state: &mut Conversation,
        client: &Client,
    ) {
        #[cfg(feature = "agent-network")]
        if let Some(old_tools) = state.agent_tools.take() {
            old_tools.close();
        }
        if let Some(old) = state.client.replace(client.clone()) {
            let _ = old.shutdown().await;
        }
        if state.backend != backend {
            state.projects.clear();
            state.picker.clear();
            state.selected_cwd = None;
            state.mirror = None;
        }
        state.backend = backend.into();
        state.created_at = Instant::now();
        if !matches!(platform, "matrix" | "cli") {
            state.last_activity = state.created_at;
            state.message_count = 0;
            state.input_chars = 0;
            state.output_chars = 0;
        }
    }

    pub(super) async fn new_configured_session(&self, client: &Client, backend: &str) -> Result<String> {
        let defaults = crate::backend::session_defaults::SessionDefaults::read(self.backend_config(backend)?)?;
        let session = client.new_session().await?;
        defaults.apply(client).await?;
        Ok(session)
    }

    pub(super) fn backend_identity(&self, backend: &str) -> Result<String> {
        let config = self.backend_config(backend)?;
        let provider_identity = if backend == "soulsteads" {
            format!("{}{}", crate::backend::harness_provider::Catalog::identity_suffix(config)?, crate::backend::harness_generated::Generated::identity_suffix(config)?)
        } else {
            String::new()
        };
        if !string(config, "backendId").is_empty() {
            if let Some(home) = self.agent_home(backend)? {
                return Ok(format!(
                    "{};agent-home:{}{}",
                    string(config, "backendId"),
                    home.display(),
                    provider_identity
                ));
            }
            return Ok(format!("{}{provider_identity}", string(config, "backendId")));
        }
        let identity = std::iter::once(string(config, "command").to_owned())
            .chain(strings(config, "args"))
            .collect::<Vec<_>>();
        let base = format!(
            "command-sha256:{:x}",
            Sha256::digest(serde_json::to_vec(&identity)?)
        );
        Ok(format!("{}{provider_identity}", self
            .agent_home(backend)?
            .map(|home| format!("{base};agent-home:{}", home.display()))
            .unwrap_or(base)))
    }
    pub(super) async fn clear_stored(&self, platform: &str, context: &str, backend: &str) -> Result<bool> {
        let Some(entry) = self.store.get(platform, context, backend)? else {
            return Ok(false);
        };
        // Never delete a session through a changed backend or a picked/foreign cwd.
        let directory = self.expected_directory(platform, context, backend)?;
        if entry.cwd != directory.to_string_lossy()
            || entry.backend_id != self.backend_identity(backend)?
        {
            return Ok(false);
        }
        let config = self.backend_config(backend)?;
        let profile = if self.agent_home(backend)?.is_none() && backend == "opencode" {
            config["profileDir"]
                .as_str()
                .filter(|value| !value.is_empty())
        } else {
            None
        };
        let applied = match profile
            .map(|profile| crate::profile::apply(profile, &directory))
            .transpose()
        {
            Ok(applied) => applied,
            // Unsafe or unavailable profile preparation must not authorize an
            // ACP launch, but must not prevent forgetting the local binding.
            Err(_) => return Ok(false),
        };
        if let Some(applied) = &applied
            && applied.verify().is_err()
        {
            return Ok(false);
        }
        if let Ok((client, _)) = self.launch(backend, &directory).await {
            let deleted = if client.load_session(&entry.session_id, true).await.is_ok() {
                client.delete_session().await.is_ok()
            } else {
                false
            };
            let _ = client.shutdown().await;
            return Ok(deleted);
        }
        Ok(false)
    }
    pub(super) async fn launch(&self, backend: &str, directory: &Path) -> Result<(Client, String)> {
        self.launch_with_extra(backend, directory, None, false).await
    }

    #[cfg(unix)]
    pub(super) async fn open_workspace_home(
        &self,
        owner: &str,
        selection: &crate::home_link::WorkspaceHomeLink,
    ) -> Result<(Client, Option<crate::home_link::HomeBinding>)> {
        use crate::home_link::{HomeBinding, LAUNCH_ENV, LinkFailure};
        let (link, directory) = self.check_workspace_home_scope(owner, selection)?;
        if std::fs::canonicalize(&directory).ok().as_deref() != Some(&directory) {
            bail!(LinkFailure::Unavailable);
        }
        let approved = link
            .preview(&directory)
            .await?
            .launch
            .context(LinkFailure::Approval)?;
        let (command, args) = crate::adapters::launch::resolve(
            "codex",
            "builtin:codex",
            Vec::new(),
            None,
            Transport::Acp,
        )?;
        let client = Client::connect(
            Transport::Acp,
            Options {
                command,
                args,
                cwd: directory.clone(),
                env: BTreeMap::from([(LAUNCH_ENV.into(), serde_json::to_string(&approved)?)]),
                inherit_env: false,
                timeout: Duration::from_secs(300),
            },
            Vec::new(),
        )
        .await
        .map_err(|_| LinkFailure::Unavailable)?;

        let attachment: Result<Option<HomeBinding>> = async {
            match &selection.binding {
                HomeBinding::Pending => {
                    let id = client
                        .new_session()
                        .await
                        .map_err(|_| LinkFailure::NewThread)?;
                    let thread =
                        uuid::Uuid::parse_str(&id).map_err(|_| LinkFailure::NewThread)?;
                    Ok(Some(HomeBinding::Native {
                        thread,
                        workspace: directory,
                    }))
                }
                HomeBinding::Native { thread, workspace } if *workspace == directory => {
                    client
                        .load_session(&thread.to_string(), true)
                        .await
                        .map_err(|_| LinkFailure::History)?;
                    Ok(None)
                }
                _ => bail!(LinkFailure::Binding),
            }
        }
        .await;
        match attachment {
            Ok(binding) => Ok((client, binding)),
            Err(error) => {
                let _ = client.shutdown().await;
                Err(error)
            }
        }
    }

    #[cfg(feature = "agent-network")]
    pub(super) fn agent_tool_owner(&self, platform: &str, context: &str, backend: &str) -> bool {
        if let Some((_, peer)) = &self.gateway_peer {
            return platform == "workspace" && peer.conversation.to_string() == context && peer.backend == backend;
        }
        self.config["agentMessaging"]["tools"]["enabled"] == true
            && self.config["agentMessaging"]["tools"]["harness"] == backend
            && self.config["agentMessaging"]["agents"]
                .as_array()
                .is_some_and(|agents| {
                    agents.iter().any(|agent| {
                        agent["target"]["platform"] == platform
                            && agent["target"]["context"] == context
                            && agent["target"]["backend"] == backend
                    })
                })
    }

    fn backend_launch_command(
        &self,
        backend: &str,
        config: &Value,
    ) -> Result<(String, Vec<String>)> {
        let command = string(config, "command");
        if command.is_empty() {
            bail!("Backend executable not configured");
        }
        crate::adapters::launch::resolve(
            backend,
            command,
            strings(config, "args"),
            self.env
                .get("OPENCODE_PATH")
                .filter(|path| Path::new(path).is_file())
                .map(String::as_str),
            Transport::select(backend, config)?,
        )
    }

    /// Inspect the default ACP launch target without spawning it.
    /// This does not validate a built-in adapter's downstream runtime or login.
    pub fn check_startup_adapter(&self) -> Result<()> {
        let backend = self.config["acp"]["defaultBackend"]
            .as_str()
            .unwrap_or("opencode");
        let config = self.backend_config(backend)?;
        let (command, _) = self.backend_launch_command(backend, config)?;
        let command = Path::new(&command);
        let cwd = self
            .agent_home(backend)?
            .unwrap_or(std::env::current_dir()?);
        let executable = |path: &Path| {
            std::fs::metadata(path).is_ok_and(|metadata| {
                if !metadata.is_file() {
                    return false;
                }
                #[cfg(unix)]
                {
                    use std::os::unix::ffi::OsStrExt;
                    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
                        return false;
                    };
                    // SAFETY: the path is a live, NUL-terminated string.
                    // Check the effective service identity, not a mode bit
                    // that might apply only to a different user.
                    unsafe {
                        libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS)
                            == 0
                    }
                }
                #[cfg(not(unix))]
                true
            })
        };
        let found = if command.is_absolute() || command.components().count() > 1 {
            executable(&cwd.join(command))
        } else {
            let search = config["env"]["PATH"]
                .as_str()
                .map(std::ffi::OsString::from)
                .or_else(|| {
                    (backend == "opencode")
                        .then(|| self.env.get("PATH").map(std::ffi::OsString::from))
                        .flatten()
                })
                .or_else(|| std::env::var_os("PATH"));
            search.is_some_and(|search| {
                std::env::split_paths(&search).any(|directory| {
                    let path = cwd.join(directory).join(command);
                    executable(&path)
                        || (cfg!(windows)
                            && path.extension().is_none()
                            && executable(&path.with_extension("exe")))
                })
            })
        };
        anyhow::ensure!(found, "Default adapter executable is not available");
        Ok(())
    }

    async fn launch_with_extra(
        &self,
        backend: &str,
        directory: &Path,
        extra_server: Option<Value>,
        goal_status: bool,
    ) -> Result<(Client, String)> {
        if let Some(home) = self.agent_home(backend)? {
            let actual = std::fs::canonicalize(directory).with_context(|| {
                format!(
                    "Configured agent home is unavailable: {}",
                    directory.display()
                )
            })?;
            if actual != home || !actual.is_dir() {
                bail!("Configured agent home rejects a foreign or unavailable workspace");
            }
        }
        let config = self.backend_config(backend)?;
        let (command, args) = self.backend_launch_command(backend, config)?;
        let identity = self.backend_identity(backend)?;
        let mut env: BTreeMap<String, String> = if backend == "opencode" {
            self.env.clone()
        } else {
            BTreeMap::new()
        };
        env.extend(
            config["env"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(key, value)| value.as_str().map(|value| (key.clone(), value.into()))),
        );
        const LOCAL_TOOLS_GRANT: &str = "SOULSTEADS_LOCAL_AGENT_TOOLS_GRANT";
        const REVIEW_TOOLS_GRANT: &str = "SOULSTEADS_LOCAL_AGENT_REVIEW_GRANT";
        env.remove(LOCAL_TOOLS_GRANT);
        env.remove(REVIEW_TOOLS_GRANT);
        env.remove(crate::home_link::LAUNCH_ENV);
        #[cfg(unix)]
        if self.guard_workspace_directory
            && self.config["acp"]["agentHome"].as_str().is_some_and(|path| directory == Path::new(path))
        {
            crate::workspace::directory_choices::check_working_directory(directory)?;
            crate::workspace::directory_choices::check_launch(&command, |key| env.get(key).map(String::as_str))?;
        }
        #[cfg(feature = "agent-network")]
        if backend == "codex"
            && let Some(server) = extra_server.as_ref()
            && let Some(fingerprint) =
                crate::delivery::agent_tools::runtime_grant_fingerprint(server)
        {
            if self.review_queue.is_some() {
                env.insert(REVIEW_TOOLS_GRANT.into(), fingerprint.clone());
            }
            env.insert(LOCAL_TOOLS_GRANT.into(), fingerprint);
        }
        let mut servers = config["mcpServers"].as_array().cloned().unwrap_or_default();
        if let Some(server) = extra_server {
            servers.push(server);
        }
        let client = Client::connect_scoped(
            Transport::select(backend, config)?,
            Options {
                command,
                args,
                cwd: directory.to_owned(),
                env,
                inherit_env: backend == "opencode" && self.inherit_opencode_env,
                timeout: Duration::from_secs(300),
            },
            servers,
            goal_status,
        )
        .await?;
        if backend == "soulsteads" {
            client.enable_serial_followups();
        }
        Ok((client, identity))
    }

    pub(super) async fn attach(
        &self,
        event: &Event,
        context: &str,
        attachment: Attachment<'_>,
        state: &mut Conversation,
        sink: &dyn Sink,
    ) -> Result<()> {
        let Attachment {
            backend,
            session,
            expected_identity,
            reload,
        } = attachment;
        let cwd = session["cwd"].as_str().context("Invalid project path")?;
        let session_id = session["sessionId"]
            .as_str()
            .context("Invalid saved session")?;
        if !self.configured_cwd_allows(backend, cwd)? {
            bail!("Configured agent home rejects a foreign session workspace");
        }
        let identity = self.backend_identity(backend)?;
        if expected_identity.is_some_and(|expected| expected != identity) {
            bail!("Stored backend identity differs");
        }
        self.revoke_local_client(&event.platform, context);
        #[cfg(feature = "agent-network")]
        let tool_session = if self.agent_tool_owner(&event.platform, context, backend) {
            let bridge = self.agent_tools.get().context(
                "agentMessaging.tools is enabled but Bridge::prepare_agent_tools was not called",
            )?;
            Some(crate::delivery::agent_tools::AgentToolSession::start(bridge.clone()).await?)
        } else {
            None
        };
        #[cfg(feature = "agent-network")]
        let launch = if let Some(session) = &tool_session {
            self.launch_with_extra(
                backend,
                Path::new(cwd),
                Some(session.registration()),
                false,
            )
                .await
        } else {
            self.launch(backend, Path::new(cwd)).await
        };
        #[cfg(not(feature = "agent-network"))]
        let launch = self.launch(backend, Path::new(cwd)).await;
        let (client, identity) = match launch {
            Ok(launch) => launch,
            Err(error) => {
                #[cfg(feature = "agent-network")]
                if let Some(session) = &tool_session {
                    session.close();
                }
                return Err(error);
            }
        };
        let publication = async {
            let mut unavailable = false;
            let history = match client.load_session(session_id, false).await {
                Ok(history) => history,
                Err(_) => {
                    unavailable = true;
                    client.load_session(session_id, true).await?;
                    vec![]
                }
            };
            self.store.set(
                Entry {
                    connector: event.platform.clone(),
                    thread_id: context.into(),
                    session_id: session_id.into(),
                    cwd: cwd.into(),
                    backend_id: identity,
                    updated_at: chrono::Utc::now().to_rfc3339(),
                    backend: backend.into(),
                },
                false,
            )?;
            Ok::<_, anyhow::Error>((history, unavailable))
        }
        .await;
        let (history, unavailable) = match publication {
            Ok(published) => published,
            Err(error) => {
                let _ = client.shutdown().await;
                #[cfg(feature = "agent-network")]
                if let Some(session) = &tool_session {
                    session.close();
                }
                return Err(error);
            }
        };
        #[cfg(feature = "agent-network")]
        if let Some(previous) = state.agent_tools.take() {
            previous.close();
        }
        if let Some(previous) = state.client.replace(client) {
            let _ = previous.close_session().await;
            let _ = previous.shutdown().await;
        }
        #[cfg(feature = "agent-network")]
        {
            state.agent_tools = tool_session;
        }
        state.backend = backend.into();
        state.selected_cwd = Some(cwd.into());
        state.handoff = Default::default();
        let header = if reload {
            "Reloaded session"
        } else {
            "Attached to session"
        };
        let text = format!(
            "{header}: {}\nProject: {cwd}\nSession: {session_id}\n\n{}",
            session["title"]
                .as_str()
                .filter(|title| !title.is_empty())
                .unwrap_or("(untitled session)"),
            history_message(&history, unavailable)
        );
        sink.emit(json!({"type":"response","text":text})).await
    }
    /// Check the literal configured command using file metadata only. A bare
    /// name, relative path, or built-in adapter cannot be checked without its
    /// launch environment. Other metadata errors also leave availability unknown.
    pub fn absolute_backend_is_unavailable(&self, backend: &str) -> bool {
        let Ok(config) = self.backend_config(backend) else {
            return false;
        };
        absolute_path_unavailable(Path::new(string(config, "command")))
    }

    /// Validate descriptors and known missing absolute paths only. Never
    /// spawn an adapter, read its credentials, or imply it can authenticate.
    pub(super) fn backend_switch_status(
        &self,
        backend: &str,
    ) -> std::result::Result<(), BackendSwitchIssue> {
        if !CHAT_BACKENDS.contains(&backend) {
            return Err(BackendSwitchIssue::Unsupported);
        }
        let unconfigured = if backend == "soulsteads" {
            BackendSwitchIssue::SoulsteadsUnconfigured
        } else {
            BackendSwitchIssue::Unconfigured
        };
        let config = self.backend_config(backend).map_err(|_| unconfigured)?;
        let command = string(config, "command");
        if command.trim().is_empty() {
            return Err(unconfigured);
        }
        self.backend_launch_command(backend, config)
            .map_err(|_| BackendSwitchIssue::LauncherUnavailable)?;
        if absolute_path_unavailable(Path::new(command)) {
            return Err(BackendSwitchIssue::LauncherUnavailable);
        }
        // A third-party ACP adapter named pi may not start the stock CLI.
        if backend == "pi"
            && (command == "builtin:pi"
                || Path::new(command).file_stem().is_some_and(|name| name == "pi-acp-rust"))
            && let Some(path) = config["env"]["PI_PATH"]
                .as_str()
                .or_else(|| config["env"]["PI_ACP_PI_COMMAND"].as_str())
            && absolute_path_unavailable(Path::new(path))
        {
            return Err(BackendSwitchIssue::PiPathUnavailable);
        }
        Ok(())
    }

    pub(super) fn backend_config(&self, backend: &str) -> Result<&Value> {
        if !CHAT_BACKENDS.contains(&backend) {
            bail!("Unknown or unconfigured backend");
        }
        if self.config["acp"]["backends"][backend].is_object() {
            return Ok(&self.config["acp"]["backends"][backend]);
        }
        if backend == "opencode" {
            return Ok(&self.config["acp"]);
        }
        bail!("Unknown or unconfigured backend")
    }
}

#[cfg(test)]
#[path = "../../tests/support/acp_fixture_path.rs"]
mod profile_fixture_path;

#[cfg(test)]
mod session_profile_tests {
    use super::*;

    #[tokio::test]
    async fn named_profile_uses_advertised_defaults_only_for_a_new_session() {
        let root = tempfile::tempdir().unwrap();
        let options = json!([
            {"id":"model","category":"model","currentValue":"one",
             "options":[{"options":[{"value":"one"},{"value":"two"}]}]},
            {"id":"effort","category":"thought_level","currentValue":"low",
             "options":[{"value":"low"},{"value":"high"}]},
        ]);
        let make_bridge = |model: &str, name: &str| -> Bridge {
            let config = crate::config::load(
                &json!({
                    "sessionStorePath":root.path().join(name),
                    "acp":{
                        "command":profile_fixture_path::acp_fixture(),"args":[],
                        "env":{"ACP_FIXTURE_CONFIG_OPTIONS":options.to_string()},
                        "sessionDefaults":{"model":model,"reasoningEffort":"high"}
                    }
                }).to_string(),
                &BTreeMap::new(),
            ).unwrap();
            Bridge::new(config,BTreeMap::new(),root.path().join("sessions")).unwrap()
        };
        let bridge = make_bridge("two","store.json");
        let mut state = Conversation::default();
        let client = bridge.open("web","fixture","opencode",&mut state).await.unwrap();
        let options = client.config_options().await;
        assert_eq!(options[0]["currentValue"], "two");
        assert_eq!(options[1]["currentValue"], "high");
        client.set_option("model","one").await.unwrap();
        let attached = bridge.open("web","fixture","opencode",&mut state).await.unwrap();
        assert_eq!(attached.config_options().await[0]["currentValue"],"one");
        client.shutdown().await.unwrap();

        let rejected = make_bridge("not-advertised","rejected.json");
        let mut state = Conversation::default();
        let error = rejected.open("web","negative","opencode",&mut state).await.err().unwrap();
        assert!(error.to_string().contains("not advertised"));
        assert!(rejected.store.get("web","negative","opencode").unwrap().is_none());
    }
}
