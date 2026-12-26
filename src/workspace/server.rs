use super::{
    Config,
    login::{AttemptError, Login},
    owner::Mode,
    recovery,
};
use crate::{
    home_link::{HomeBinding, HomeState, WorkspaceHomeLink},
    private_journal::Disk,
    runtime::{Bridge, Sink, WorkspaceHomeTurn, WorkspaceToolApprovals},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Form, Json, Router,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    sync::{Arc, Mutex as RegistryLock},
    time::{Duration, Instant},
};
use tokio::{
    net::{TcpListener, TcpSocket, UnixListener},
    sync::{Mutex, watch},
};
use uuid::Uuid;

#[path = "server/activity.rs"]
mod activity;
use activity::{ActivityLog, append_limited};

#[path = "server/execution.rs"]
mod execution;

#[path = "server/manager_login.rs"]
mod manager_login;

#[path = "help.rs"]
mod help;
#[path = "store.rs"]
mod store;
use store::{JOURNAL, Store, Transaction};

const MAX_JOURNAL: usize = 32 * 1024 * 1024;
const MAX_SESSIONS: usize = 128;
const LEGACY_MAX_TURNS: usize = 128;
const MAX_PROMPT: usize = 24 * 1024;
const MAX_TURN_BODY: usize = 8 * 1024 * 1024;
const MAX_IMAGE_FILE_BYTES: usize = crate::media::WORKSPACE_MAX_ATTACHMENT_BYTES;
const MAX_IMAGES: usize = crate::media::WORKSPACE_MAX_ATTACHMENT_FILES;
// Keep room for escaped prompt text (at most twice MAX_PROMPT), session ID,
// fields, and framing. The ACP sender still enforces the serialized frame cap.
const IMAGE_WIRE_HEADROOM: usize = 128 * 1024;
const MAX_REPLY: usize = 64 * 1024;
const MAX_ACTIVE: usize = 4;
const MAX_RECENT_ACTIVITY: usize = 8;
const MAX_APPROVALS: usize = 32;
const APPROVAL_LIFETIME: Duration = Duration::from_secs(45 * 60);
const TYPING_WINDOW: Duration = Duration::from_secs(2);
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

type Error = (StatusCode, &'static str);
type Api<T> = std::result::Result<T, Error>;
const NOT_FOUND: Error = (StatusCode::NOT_FOUND, "Conversation or agent not found");
const CONFLICT: Error = (
    StatusCode::CONFLICT,
    "The conversation changed. Reload it before saving.",
);
const STORAGE: Error = (
    StatusCode::SERVICE_UNAVAILABLE,
    "Workspace state is unavailable",
);
const STOPPING: Error = (StatusCode::SERVICE_UNAVAILABLE, "Workspace is stopping");
const MODEL_PROFILE_PENDING: Error=(StatusCode::CONFLICT,"Model profile saved. Restart Messaging or cancel the saved replacement before sending a message.");
const MODEL_PROFILE_NEW_CHAT: Error=(StatusCode::FAILED_DEPENDENCY,"This conversation belongs to an earlier model profile. Start a new approved chat; its existing history is retained.");
const BACKEND_UNAVAILABLE: Error = (
    StatusCode::FAILED_DEPENDENCY,
    "Message not sent. The configured backend executable is unavailable. Check the agent configuration and try again.",
);

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Conversation {
    id: Uuid,
    agent: String,
    title: String,
    archived: bool,
    revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    creation: Option<Creation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    home_link: Option<WorkspaceHomeLink>,
    // A selected backend is an immutable conversation binding, not a native
    // selector or a change to the agent's default. Legacy rows remain None.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backend: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Creation {
    request: Uuid,
    title: String,
}

fn summary(row: &Conversation) -> Value {
    let mut value = json!({"id": row.id, "agent": row.agent, "title": row.title,
           "archived": row.archived, "revision": row.revision});
    if let Some(backend) = &row.backend {
        value["selectedBackend"] = json!(backend);
    }
    value
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum TurnState {
    Running,
    Completed,
    Cancelled,
    Stopped,
    Interrupted,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Turn {
    id: Uuid,
    conversation: Uuid,
    state: TurnState,
    text: String,
    attachments: usize,
    reply: String,
    reply_truncated: bool,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    owner: String,
    settings: Settings,
    conversations: Vec<Conversation>,
    turns: Vec<Turn>,
}

impl Document {
    fn validate(&self, owner: &str) -> Result<()> {
        ensure!(
            self.version == 1 && self.owner == owner,
            "Workspace journal version or owner mismatch"
        );
        ensure!(
            self.settings.revision > 0
                && self
                    .settings
                    .default_agent
                    .as_deref()
                    .is_none_or(valid_agent),
            "Invalid workspace settings"
        );
        ensure!(
            self.conversations.len() <= MAX_SESSIONS,
            "Workspace conversation limit exceeded"
        );
        let mut ids = BTreeSet::new();
        let mut requests = BTreeSet::new();
        let mut native_bindings = BTreeSet::new();
        for row in &self.conversations {
            if let Some(backend) = &row.backend {
                ensure!(
                    row.home_link.is_none()
                        && matches!(
                            backend.as_str(),
                            "opencode" | "codex" | "claude" | "pi" | "copilot" | "soulsteads"
                        ),
                    "Invalid explicit Workspace backend binding"
                );
            }
            if let Some(link) = &row.home_link {
                link.validate()?;
                if let HomeBinding::Native { thread, .. } = &link.binding {
                    ensure!(
                        native_bindings.insert((&row.agent, *thread)),
                        "Duplicate Workspace Home native binding"
                    );
                }
            }
            ensure!(
                row.id.get_version_num() == 4
                    && ids.insert(row.id)
                    && row.revision > 0
                    && valid_agent(&row.agent)
                    && valid_title(&row.title)
                    && row.creation.as_ref().is_none_or(|creation| {
                        creation.request.get_version_num() == 4
                            && requests.insert(creation.request)
                            && valid_title(&creation.title)
                    }),
                "Invalid workspace conversation"
            );
        }
        ensure!(
            self.turns.len() <= LEGACY_MAX_TURNS,
            "Legacy workspace turn limit exceeded"
        );
        let mut turn_ids = BTreeSet::new();
        let mut active = BTreeSet::new();
        for turn in &self.turns {
            validate_turn(turn)?;
            ensure!(
                turn_ids.insert(turn.id)
                    && ids.contains(&turn.conversation)
                    && (turn.state != TurnState::Running || active.insert(turn.conversation)),
                "Invalid workspace turn"
            );
        }
        ensure!(
            active.len() <= MAX_ACTIVE,
            "Too many active workspace turns"
        );
        Ok(())
    }
}

fn validate_turn(turn: &Turn) -> Result<()> {
    ensure!(
        turn.id.get_version_num() == 4
            && turn.conversation.get_version_num() == 4
            && valid_prompt(&turn.text, turn.attachments)
            && turn.reply.len() <= MAX_REPLY
            && (turn.state != TurnState::Running || turn.reply.is_empty() && !turn.reply_truncated),
        "Invalid workspace turn"
    );
    Ok(())
}

fn storage(_: anyhow::Error) -> Error {
    STORAGE
}

fn valid_agent(id: &str) -> bool {
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    id.len() <= 64
        && id.bytes().next().is_some_and(alnum)
        && id.bytes().all(|b| alnum(b) || b == b'-')
}

fn valid_title(title: &str) -> bool {
    !title.is_empty()
        && title == title.trim()
        && title.len() <= 240
        && !title.chars().any(char::is_control)
}

fn valid_prompt(text: &str, images: usize) -> bool {
    (!text.trim().is_empty() || images > 0)
        && images <= MAX_IMAGES
        && text.len() <= MAX_PROMPT
        && text.chars().all(valid_transcript_char)
}

// Direct Workspace turns carry prompts only, not connector controls. The
// authenticated UI handles these names locally (or explains unavailable
// controls). Reject them here too before cooldown, reservation or dispatch:
// older clients must not forward a backend/configuration command as a prompt.
fn workspace_control_prompt(text: &str) -> bool {
    let Some(token) = text.split_whitespace().next() else {
        return false;
    };
    matches!(
        token.to_ascii_lowercase().as_str(),
        "/" | "/search"
            | "/file"
            | "/status"
            | "/backend"
            | "/bridge-config"
            | "/bridge_config"
            | "/stop"
            | "/cancel"
            | "/help"
            | "/commands"
            | "/h"
            | "/model"
            | "/models"
            | "/effort"
            | "/mode"
            | "/agent"
            | "/config"
            | "/compact"
            | "/clear"
            | "/reset"
            | "/restart"
            | "/p"
            | "/projects"
            | "/s"
            | "/sessions"
            | "/m"
            | "/mirror"
            | "/r"
            | "/reload"
            | "/d"
            | "/detach"
            | "/resume"
            | "/recover"
            | "/approve"
            | "/deny"
    )
}

#[test]
fn workspace_reserves_shared_bridge_commands_at_both_boundaries() {
    let script = include_str!("../../assets/workspace.js");
    for &(name, _) in crate::runtime::BRIDGE_CHAT_COMMANDS {
        let command = format!("/{name}");
        assert!(workspace_control_prompt(&command), "{command}");
        assert!(
            script.contains(&format!("'{command}'")),
            "{command} missing in Workspace UI"
        );
    }
    for prompt in [
        "/fixture-native argument",
        "/some/path",
        "Explain /backend",
        "/backend-other",
    ] {
        assert!(!workspace_control_prompt(prompt), "{prompt}");
    }
}

fn valid_transcript_char(c: char) -> bool {
    !c.is_control() || matches!(c, '\n' | '\r' | '\t')
}

#[derive(Clone)]
struct App {
    core: Arc<Core>,
    workers: Arc<Mutex<tokio::task::JoinSet<()>>>,
    stop: watch::Receiver<bool>,
}

struct Core {
    config: Arc<Config>,
    editor: Option<Arc<super::ConfigurationEditor>>,
    telegram_controls: BTreeMap<String, crate::connectors::http::TelegramControl>,
    login: Option<Login>,
    agents: Arc<BTreeMap<String, Arc<Bridge>>>,
    cooldowns: BTreeMap<String, Arc<Mutex<Option<Instant>>>>,
    disk: Arc<Mutex<Store>>,
    turns: Arc<RegistryLock<Workers>>,
    recovery_probe: tokio::sync::Semaphore,
    model_replies: RegistryLock<BTreeSet<String>>,
    stopping: AtomicBool,
    // Only Rust tests can inject their disposable loopback provider. No
    // manifest, CLI, environment or HTTP field can change production probes.
    #[cfg(test)]
    credential_fixture_origin: Option<String>,
    #[cfg(test)]
    write_fault: Arc<std::sync::atomic::AtomicU8>,
}

impl std::ops::Deref for App {
    type Target = Core;
    fn deref(&self) -> &Core {
        &self.core
    }
}

impl Core {
    fn model_replacement_pending(&self,agent:&str)->bool{
        agent=="local" && self.editor.as_ref().is_some_and(|editor|editor.model_replacement_pending())
    }
    fn decorate_model_reply(&self,value:&mut Value){
        let Ok(observed)=self.model_replies.lock() else{return;};
        for agent in value["agents"].as_array_mut().into_iter().flatten(){
            for backend in agent["backends"].as_array_mut().into_iter().flatten(){
                if let Some(fields)=backend.as_object_mut(){
                    let verified=fields.remove("harnessProfileIdentity").and_then(|identity|identity.as_str().map(|id|observed.contains(id))).unwrap_or(false);
                    if fields.contains_key("harnessGenerated"){fields.insert("modelReplyVerifiedThisRun".into(),verified.into());}
                }
            }
        }
    }
    // Conversation metadata and turn rows share one transactional store.
    async fn journal<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Document) -> Api<(T, bool)> + Send + 'static,
    ) -> Api<T> {
        self.journal_with(move |doc, _| op(doc)).await
    }

    async fn journal_with<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Document, &Transaction<'_>) -> Api<(T, bool)> + Send + 'static,
    ) -> Api<T> {
        self.journal_transaction(false, op).await
    }

    async fn journal_transaction<T: Send + 'static>(
        &self,
        settle: bool,
        op: impl FnOnce(&mut Document, &Transaction<'_>) -> Api<(T, bool)> + Send + 'static,
    ) -> Api<T> {
        let disk = self.disk.clone().lock_owned().await;
        // A started blocking transaction retains the guard on caller cancellation.
        if !settle && self.stopping.load(Ordering::Acquire) {
            return Err(STOPPING);
        }
        let config = self.config.clone();
        let turns = self.turns.clone();
        #[cfg(test)]
        let fault = self.write_fault.clone();
        tokio::task::spawn_blocking(move || {
            let commit = |tx: Transaction<'_>, _changed: bool| -> Api<()> {
                #[cfg(test)]
                let fault = if _changed {
                    fault.swap(0, Ordering::SeqCst)
                } else {
                    0
                };
                #[cfg(test)]
                if fault == 1 {
                    return Err(STORAGE);
                }
                tx.commit().map_err(storage)?;
                #[cfg(test)]
                if fault == 2 {
                    return Err(STORAGE);
                }
                Ok(())
            };
            // A browser can retain progress handles, but only the worker owns
            // its registration. Reconcile known results before lost workers.
            let (live, pending) = {
                let turns = turns.lock().unwrap();
                let live = turns.active.keys().copied().collect::<BTreeSet<_>>();
                let ready = turns
                    .pending
                    .iter()
                    .filter(|(id, _)| !live.contains(*id))
                    .map(|(id, result)| (*id, result.clone()))
                    .collect::<BTreeMap<_, _>>();
                (live, ready)
            };
            let recovery = disk.begin().map_err(storage)?;
            let mut doc = recovery.load(&config.owner).map_err(storage)?;
            let mut recovered = false;
            for (id, result) in &pending {
                let mut row = recovery.get(*id).map_err(storage)?.ok_or(STORAGE)?;
                if row.state == TurnState::Running {
                    row.state = result.state;
                    row.reply.clone_from(&result.reply);
                    row.reply_truncated = result.reply_truncated;
                    recovery.finish(&row).map_err(storage)?;
                    recovered = true;
                } else if row.state != result.state
                    || row.reply != result.reply
                    || row.reply_truncated != result.reply_truncated
                {
                    return Err(STORAGE);
                }
            }
            for mut row in recovery.running().map_err(storage)? {
                if !doc.conversations.iter().any(|c| c.id == row.conversation) {
                    return Err(STORAGE);
                }
                if !live.contains(&row.id) {
                    row.state = TurnState::Interrupted;
                    recovery.finish(&row).map_err(storage)?;
                    recovered = true;
                }
            }
            // Preserve recovery even when the subsequent HTTP operation fails.
            commit(recovery, recovered)?;
            if !pending.is_empty() {
                let mut turns = turns.lock().unwrap();
                for id in pending.keys() {
                    turns.pending.remove(id);
                }
            }
            let tx = disk.begin().map_err(storage)?;
            let (output, changed) = op(&mut doc, &tx)?;
            if changed {
                tx.save(&doc, &config.owner).map_err(storage)?;
            }
            commit(tx, changed)?;
            Ok(output)
        })
        .await
        .map_err(|_| STORAGE)?
    }

    // A native thread can be created before this write. No user prompt can
    // reach it until the current turn's exact binding is durable here.
    async fn publish_home_binding(
        &self,
        conversation: Uuid,
        turn: Uuid,
        expected: WorkspaceHomeLink,
        binding: HomeBinding,
    ) -> Api<()> {
        self.journal_with(move |doc, tx| {
            if !tx.get(turn).map_err(storage)?.is_some_and(|row| {
                row.conversation == conversation && row.state == TurnState::Running
            }) {
                return Err(CONFLICT);
            }
            let row = doc
                .conversations
                .iter_mut()
                .find(|row| row.id == conversation)
                .ok_or(STORAGE)?;
            let link = row
                .home_link
                .as_mut()
                .filter(|link| {
                    **link == expected
                        && link.state == HomeState::Active
                        && link.binding == HomeBinding::Pending
                })
                .ok_or(CONFLICT)?;
            link.binding = binding;
            Ok(((), true))
        })
        .await
    }

    fn register(&self, id: Uuid, sink: Arc<TurnSink>) -> Worker<'_> {
        self.turns.lock().unwrap().active.insert(id, sink);
        Worker { core: self, id }
    }

    fn progress(&self, id: Uuid) -> Option<Arc<TurnSink>> {
        let turns = self.turns.lock().unwrap();
        turns.active.get(&id).cloned()
    }
}

struct SocketPath {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl SocketPath {
    fn remove_owned(&self) -> Result<()> {
        use std::io::ErrorKind::NotFound;

        let metadata = match fs::symlink_metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == NotFound => return Ok(()),
            Err(error) => return Err(error).context("Could not inspect private workspace socket"),
        };
        ensure!(
            metadata.file_type().is_socket()
                && (metadata.dev(), metadata.ino()) == (self.dev, self.ino),
            "Private workspace socket path changed; replacement left untouched"
        );
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == NotFound => Ok(()),
            Err(error) => Err(error).context("Could not remove private workspace socket"),
        }
    }
}

impl Drop for SocketPath {
    fn drop(&mut self) {
        let _ = self.remove_owned();
    }
}

enum Listener {
    Local(TcpListener),
    Unix(UnixListener),
}

pub struct Workspace {
    core: Arc<Core>,
    listener: Listener,
    socket: Option<SocketPath>,
    manager_login: Option<(manager_login::SameUserListener, SocketPath)>,
}

/// Older releases saved Home selections beside ACP sessions, outside SQLite.
fn migrate_home_links(
    disk: &Store,
    config: &Config,
    agents: &BTreeMap<String, Arc<Bridge>>,
) -> Result<()> {
    let tx = disk.begin()?;
    let mut document = tx.load(&config.owner)?;
    let mut migrated = BTreeSet::new();
    for row in &mut document.conversations {
        if config.agent_network().enabled
            && config
                .agent_network()
                .peers
                .iter()
                .any(|peer| peer.conversation == row.id)
        {
            ensure!(
                !row.archived && row.backend.is_none(),
                "Workspace peer enrollment requires an active legacy direct chat"
            );
        }
        if row.home_link.is_some() || row.backend.is_some() {
            continue;
        }
        if let Some(agent) = agents.get(&row.agent) {
            let has_turns = tx.has_turns(row.id)?;
            if let Some(link) = agent.workspace_legacy_home(row.id, has_turns)? {
                row.home_link = Some(link);
                row.revision = row
                    .revision
                    .checked_add(1)
                    .context("Workspace revision exhausted")?;
                migrated.insert(row.id);
            }
        }
    }
    if !migrated.is_empty() {
        let mut native_counts = BTreeMap::new();
        for row in &document.conversations {
            if let Some(WorkspaceHomeLink {
                binding: HomeBinding::Native { thread, .. },
                ..
            }) = &row.home_link
            {
                *native_counts
                    .entry((row.agent.clone(), *thread))
                    .or_insert(0) += 1;
            }
        }
        for row in &mut document.conversations {
            if migrated.contains(&row.id)
                && let Some(link) = &mut row.home_link
                && let HomeBinding::Native { thread, .. } = &link.binding
                && native_counts
                    .get(&(row.agent.clone(), *thread))
                    .is_some_and(|count| *count > 1)
            {
                link.binding = HomeBinding::Missing;
                link.state = HomeState::UpgradeReview;
            }
        }
        tx.save(&document, &config.owner)?;
    }
    tx.commit()
}

impl Workspace {
    pub fn bind(config: Config, agents: BTreeMap<String, Arc<Bridge>>) -> Result<Self> {
        let address = config.listener_address()?;
        ensure!(
            agents.len() == config.agents.len()
                && config.agents.iter().all(|id| agents.contains_key(id)),
            "Workspace agent bindings do not match configuration"
        );
        let disk = Disk::open(&config.directory, JOURNAL, MAX_JOURNAL)?;
        let login = config
            .browser_login
            .then(|| Login::load(&disk))
            .transpose()?;
        if config.setup_only() {
            ensure!(
                login.as_ref().is_some_and(|login| matches!(login.owner_mode(), Mode::Enrollment | Mode::Account)),
                "Issue a one-time owner enrollment code while the setup-only Workspace is stopped"
            );
        }
        // Acquire the listener before initializing or recovering the journal.
        // A failed bind must not change conversation state. The guard removes
        // our socket if the journal cannot be admitted.
        let (listener, socket) = if let Some(address) = address {
            let socket = TcpSocket::new_v4()?;
            // Allow a clean restart while old HTTP connections are in TIME_WAIT.
            socket.set_reuseaddr(true)?;
            socket.bind(address.into()).context(
                "Cannot bind private workspace loopback HTTP port; check for an existing listener",
            )?;
            (Listener::Local(socket.listen(1024)?), None)
        } else {
            let path = config.socket_path();
            let listener = UnixListener::bind(&path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::AddrInUse {
                    anyhow::anyhow!("Workspace socket address is already in use")
                } else {
                    anyhow::Error::new(error).context(
                        "Cannot bind private workspace socket; check the configured directory and existing listener",
                    )
                }
            })?;
            let metadata = fs::symlink_metadata(&path)?;
            ensure!(
                metadata.file_type().is_socket(),
                "Unexpected workspace listener type"
            );
            let socket = SocketPath {
                path,
                dev: metadata.dev(),
                ino: metadata.ino(),
            };
            fs::set_permissions(&socket.path, fs::Permissions::from_mode(0o600))?;
            (Listener::Unix(listener), Some(socket))
        };
        let manager_login = config
            .manager_login_origin
            .as_ref()
            .map(|_| manager_login::bind(config.manager_login_socket()))
            .transpose()?;
        let disk = Store::open(
            disk,
            &config.directory,
            Document {
                version: 1,
                owner: config.owner.clone(),
                settings: Settings {
                    revision: 1,
                    default_agent: None,
                    show_live_progress: true,
                },
                conversations: Vec::new(),
                turns: Vec::new(),
            },
        )?;
        migrate_home_links(&disk, &config, &agents)?;
        Ok(Self {
            core: Arc::new(Core {
                config: Arc::new(config),
                editor: None,
                telegram_controls: BTreeMap::new(),
                login,
                cooldowns: agents
                    .keys()
                    .map(|agent| (agent.clone(), Arc::default()))
                    .collect(),
                agents: Arc::new(agents),
                disk: Arc::new(Mutex::new(disk)),
                turns: Arc::default(),
                recovery_probe: tokio::sync::Semaphore::new(1),
                model_replies: RegistryLock::default(),
                stopping: AtomicBool::new(false),
                #[cfg(test)]
                credential_fixture_origin: None,
                #[cfg(test)]
                write_fault: Arc::default(),
            }),
            listener,
            socket,
            manager_login,
        })
    }

    pub fn with_configuration_editor(mut self, editor: super::ConfigurationEditor) -> Self {
        Arc::get_mut(&mut self.core)
            .expect("Workspace has not started")
            .editor = Some(Arc::new(editor));
        self
    }

    pub fn with_telegram_controls(
        mut self,
        controls: BTreeMap<String, crate::connectors::http::TelegramControl>,
    ) -> Self {
        Arc::get_mut(&mut self.core)
            .expect("Workspace has not started")
            .telegram_controls = controls;
        self
    }

    pub async fn serve(self, stop: watch::Receiver<bool>) -> Result<()> {
        let app = App {
            core: self.core,
            workers: Arc::default(),
            stop: stop.clone(),
        };
        let router = Router::new()
            .route("/", get(page))
            .route("/help", get(help::page))
            .route("/login", get(login_page).post(sign_in))
            .route("/owner/enroll", post(enroll_owner).layer(DefaultBodyLimit::max(4096)))
            .route("/owner/login", post(sign_in_owner).layer(DefaultBodyLimit::max(4096)))
            .route("/login.css", get(login_styles))
            .route("/logout", post(sign_out))
            .route(manager_login::REDEEM, post(manager_login::redeem))
            .route("/workspace.js", get(script))
            .route("/workspace.css", get(styles))
            .route("/favicon.svg", get(crate::web::favicon))
            .route("/api/workspace", get(workspace))
            .route("/api/settings", get(settings).patch(save_settings))
            .route(
                "/api/configuration",
                get(gateway_configuration)
                    .patch(save_gateway_configuration)
                    .layer(DefaultBodyLimit::max(32 * 1024)),
            )
            .route(
                "/api/configuration/live-status",
                get(gateway_live_connector_status),
            )
            .route(
                "/api/configuration/complete-setup",
                post(complete_web_setup).layer(DefaultBodyLimit::max(8 * 1024)),
            )
            .route("/api/configuration/discard-setup",post(discard_web_setup).layer(DefaultBodyLimit::max(1024)))
            .route("/api/configuration/model-replacement",post(stage_model_replacement).layer(DefaultBodyLimit::max(8*1024)))
            .route("/api/configuration/cancel-model-replacement",post(cancel_model_replacement).layer(DefaultBodyLimit::max(1024)))
            .route(
                "/api/configuration/stage-credentials",
                post(stage_connector_credentials).layer(DefaultBodyLimit::max(16 * 1024)),
            )
            .route(
                "/api/configuration/test-credentials",
                post(test_connector_credentials).layer(DefaultBodyLimit::max(4096)),
            )
            .route(
                "/api/configuration/test-telegram",
                post(test_telegram_configuration).layer(DefaultBodyLimit::max(4096)),
            )
            .route(
                "/api/configuration/apply-telegram",
                post(apply_telegram_configuration).layer(DefaultBodyLimit::max(4096)),
            )
            .route(
                "/api/configuration/rotate-telegram",
                post(rotate_telegram_configuration).layer(DefaultBodyLimit::max(4096)),
            )
            .route("/api/attention", get(attention))
            .route("/api/agents/{agent}/chat", get(chat))
            .route("/api/agents/{agent}/chat/new", post(new_backend_chat))
            .route(
                "/api/agents/{agent}/home",
                get(home_preview).put(home_change),
            )
            .route(
                "/api/agents/{agent}/chat/turns",
                post(send).layer(DefaultBodyLimit::max(MAX_TURN_BODY)),
            )
            .route("/api/conversations", get(list))
            .route("/api/conversations/{id}", get(open))
            .route(
                "/api/conversations/{id}/turns",
                get(older_turns).fallback(|| async { StatusCode::NOT_FOUND }),
            )
            .route(
                "/api/conversations/{id}/turns/{turn}/activity",
                get(past_activity),
            )
            .route(
                "/api/conversations/{id}/turns/{turn}/recovery",
                get(recovery_outcome).head(|| async { StatusCode::METHOD_NOT_ALLOWED }),
            )
            .route("/api/conversations/{id}/turns/{turn}/cancel", post(cancel))
            .route(
                "/api/conversations/{id}/turns/{turn}/approvals/{approval}",
                post(decide_approval),
            )
            .fallback(|| async { StatusCode::NOT_FOUND })
            .layer(DefaultBodyLimit::max(16 * 1024))
            .layer(middleware::from_fn_with_state(app.clone(), admit))
            .with_state(app.clone());
        let (manager_listener, manager_socket) = self.manager_login.unzip();
        let manager_app = app.clone();
        let manager_stop = stop.clone();
        let shutdown = wait_for_stop(stop.clone());
        let browser = match &self.listener {
            Listener::Local(listener) => listener
                .local_addr()
                .ok()
                .and_then(super::browser_launch::foreground_after_ready),
            Listener::Unix(_) => None,
        };
        let http = async move {
            match self.listener {
                Listener::Local(listener) => {
                    axum::serve(listener, router)
                        .with_graceful_shutdown(shutdown)
                        .await
                }
                Listener::Unix(listener) => {
                    axum::serve(listener, router)
                        .with_graceful_shutdown(shutdown)
                        .await
                }
            }
        };
        let server = async move {
            if let Some(listener) = manager_listener {
                let issuer = manager_login::serve(listener, manager_app, manager_stop);
                tokio::try_join!(http, issuer).map(|_| ())
            } else {
                http.await
            }
        };
        tokio::pin!(server);
        let served = tokio::select! {
            result = &mut server => Some(result),
            () = wait_for_stop(stop) => None,
        };
        if let Some(browser) = browser {
            browser.abort();
        }
        app.stopping.store(true, Ordering::Release);
        // A slow HTTP client must not keep turn settlement from running. The
        // gateway awaits both phases and cannot call this a clean stop after
        // a timeout or storage failure.
        let (http, settlement) = tokio::join!(
            async {
                match served {
                    Some(result) => Ok(result),
                    None => tokio::time::timeout(Duration::from_secs(5), &mut server).await,
                }
            },
            tokio::time::timeout(Duration::from_secs(5), async {
                app.workers.lock().await.shutdown().await;
                app.journal_transaction(true, |_, _| Ok(((), false))).await
            }),
        );
        let socket = self
            .socket
            .as_ref()
            .map_or(Ok(()), SocketPath::remove_owned);
        let settlement = settlement
            .context("Timed out settling private workspace turns")
            .and_then(|result| {
                result.map_err(|_| {
                    anyhow::anyhow!("Could not settle private workspace turns on shutdown")
                })
            });
        let manager_socket = manager_socket
            .as_ref()
            .map_or(Ok(()), SocketPath::remove_owned);
        if settlement.is_err() {
            eprintln!("Could not settle private workspace turns on shutdown");
        }
        if socket.is_err() {
            eprintln!("Could not confirm private workspace socket removal on shutdown");
        }
        settlement
            .and(
                http.context("Timed out draining private workspace HTTP connections")
                    .and_then(|result| result.map_err(Into::into)),
            )
            .and(socket)
            .and(manager_socket)
    }
}

async fn wait_for_stop(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|requested| *requested).await;
}

fn exact_header(headers: &HeaderMap, name: &'static str, expected: &str) -> bool {
    let mut values = headers.get_all(name).iter();
    values
        .next()
        .is_some_and(|value| value.as_bytes() == expected.as_bytes())
        && values.next().is_none()
}

async fn admit(State(app): State<App>, request: Request, next: Next) -> Response {
    let safe_method = matches!(*request.method(), Method::GET | Method::HEAD);
    let path = request.uri().path();
    let manager_redeem =
        path == manager_login::REDEEM && !safe_method && app.config.manager_login_origin.is_some();
    let origin = if manager_redeem {
        app.config
            .manager_login_origin
            .as_deref()
            .unwrap_or(&app.config.origin)
    } else {
        &app.config.origin
    };
    let origin_allowed = safe_method || exact_header(request.headers(), "origin", origin);
    // Only the direct listener checks Host. The Unix socket remains behind a
    // trusted proxy and does not derive identity from any forwarded header here.
    let host_allowed = app
        .config
        .origin
        .strip_prefix("http://")
        .is_none_or(|host| {
            exact_header(request.headers(), "host", host) && request.uri().authority().is_none()
        });
    let browser_document = matches!(path, "/" | "/login" | "/owner/enroll" | "/owner/login");
    let mut response = if *app.stop.borrow() || app.stop.has_changed().is_err() {
        (StatusCode::SERVICE_UNAVAILABLE, "Workspace is stopping").into_response()
    } else if !host_allowed {
        (StatusCode::FORBIDDEN, "Workspace host denied").into_response()
    } else if let Some(login) = &app.login {
        let public = manager_redeem || matches!(path, "/login" | "/login.css" | "/logout" | "/owner/enroll" | "/owner/login");
        let admitted = !public && login.admitted(request.headers());
        if !origin_allowed {
            (StatusCode::FORBIDDEN, "Workspace origin denied").into_response()
        } else if public || admitted {
            next.run(request).await
        } else if safe_method && path == "/" {
            Redirect::to("/login").into_response()
        } else {
            (
                StatusCode::UNAUTHORIZED,
                "Sign in at /login, then refresh the workspace",
            )
                .into_response()
        }
    } else if !request.headers().contains_key("x-workspace-user") {
        (
            StatusCode::UNAUTHORIZED,
            "Sign in through the private proxy",
        )
            .into_response()
    } else if !exact_header(request.headers(), "x-workspace-user", &app.config.owner) {
        (StatusCode::FORBIDDEN, "Workspace access denied").into_response()
    } else if !origin_allowed {
        (StatusCode::FORBIDDEN, "Workspace origin denied").into_response()
    } else {
        next.run(request).await
    };
    let csp = if app.login.is_some() {
        "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"
    } else {
        CSP
    };
    // Native form navigations need a same-origin referrer policy so Chromium
    // sends the real Origin instead of `null`. Never send a cross-origin referrer.
    let referrer = if app.login.is_some() && browser_document {
        "same-origin"
    } else {
        "no-referrer"
    };
    for (name, value) in [
        ("cache-control", "no-store"),
        ("referrer-policy", referrer),
        ("x-content-type-options", "nosniff"),
        ("content-security-policy", csp),
    ] {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

async fn page(State(app): State<App>) -> Html<String> {
    let sign_out = if app.login.is_some() {
        r#"<form class="sign-out" method="post" action="/logout"><button type="submit">Sign out</button></form>"#
    } else {
        ""
    };
    Html(
        include_str!("../../assets/workspace.html")
            .replace("<!-- workspace-sign-out -->", sign_out)
            .replace(
                "<!-- workspace-setup-only -->",
                if app.config.setup_only() {
                    r#"<section class="setup-only-welcome" aria-labelledby="setup-only-heading"><h3 id="setup-only-heading">Welcome to Agent Messaging</h3><p>Your private Workspace is ready. Complete host backend setup to start chatting; no agent or external connector is running yet.</p><button id="open-setup-only" type="button" class="primary">Continue setup</button></section>"#
                } else { "" },
            )
            .replace(
                "<!-- workspace-configuration-entry -->",
                if app.editor.is_some() {
                    r#"<button id="open-configuration" class="configuration-entry" type="button" aria-controls="workspace-configuration">Configuration</button>"#
                } else {
                    ""
                },
            ),
    )
}

fn login_view(status: StatusCode, message: &'static str, mode: Mode) -> Response {
    let (title, description, fields) = match mode {
        Mode::Legacy => ("Sign in", "Enter the access key generated for this private workspace.", include_str!("../../assets/workspace-login-key.html")),
        Mode::Enrollment => ("Create the first owner account", "Enter the one-time enrollment code from the Messaging host to create your username and password.", include_str!("../../assets/workspace-owner-enroll.html")),
        Mode::Account => ("Sign in", "Sign in with your owner username and password.", include_str!("../../assets/workspace-owner-login.html")),
        Mode::Unavailable => ("Sign-in unavailable", "The private owner state could not be confirmed. Ask the local host operator to check it before retrying.", ""),
    };
    (
        status,
        Html(
            include_str!("../../assets/workspace-login.html")
                .replace("<!-- login-title -->", title)
                .replace("<!-- login-description -->", description)
                .replace("<!-- login-feedback -->", message)
                .replace("<!-- login-fields -->", fields),
        ),
    ).into_response()
}

async fn login_page(State(app): State<App>, headers: HeaderMap) -> Response {
    match &app.login {
        None => StatusCode::NOT_FOUND.into_response(),
        Some(login) if login.admitted(&headers) => Redirect::to("/").into_response(),
        Some(login) => login_view(StatusCode::OK, "", login.owner_mode()),
    }
}

async fn login_styles(State(app): State<App>) -> Response {
    if app.login.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    (
        [("content-type", "text/css; charset=utf-8")],
        include_str!("../../assets/workspace-login.css"),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignIn {
    access_key: String,
}

async fn sign_in(
    State(app): State<App>,
    headers: HeaderMap,
    Form(input): Form<SignIn>,
) -> Response {
    let Some(login) = &app.login else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // A fresh setup-only environment has no integration clients yet. Only
    // first-owner enrollment and ordinary owner sign-in are admitted here.
    if app.config.setup_only() {
        return login_view(StatusCode::UNAUTHORIZED, INVALID_LOGIN, login.owner_mode());
    }
    match login.attempt(&input.access_key, &headers) {
        Ok(cookie) => ([("set-cookie", cookie)], Redirect::to("/")).into_response(),
        Err(AttemptError::Invalid) => login_view(StatusCode::UNAUTHORIZED, INVALID_LOGIN, login.owner_mode()),

        Err(AttemptError::Unavailable) => login_view(
            StatusCode::SERVICE_UNAVAILABLE,
            r#"<p role="alert">Sign-in is temporarily unavailable.</p>"#,
            login.owner_mode(),
        ),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerEnrollment {
    code: String,
    username: String,
    password: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerCredentials {
    username: String,
    password: String,
}

const BUSY_AUTH: &str = r#"<p role="alert">Please wait a moment and try again.</p>"#;
const OWNER_UNAVAILABLE: &str = r#"<p role="alert">Owner sign-in is temporarily unavailable. Check private host setup.</p>"#;

async fn enroll_owner(State(app): State<App>, Form(input): Form<OwnerEnrollment>) -> Response {
    let Some(login) = &app.login else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if login.owner_mode() != Mode::Enrollment {
        return login_view(StatusCode::CONFLICT, r#"<p role="alert">First-owner enrollment is not available. Check the local host setup or sign in.</p>"#, login.owner_mode());
    }
    let Some(slot) = login.owner_slot().await else {
        return login_view(StatusCode::TOO_MANY_REQUESTS, BUSY_AUTH, login.owner_mode());
    };
    let core = app.core.clone();
    let prepared = tokio::task::spawn_blocking(move || {
        let value = core.login.as_ref().ok_or(AttemptError::Unavailable)
            .and_then(|login| login.prepare_owner(&input.code, &input.username, &input.password));
        (slot, value)
    }).await;
    let (slot, pending, account) = match prepared {
        Ok((slot, Ok((pending, account)))) => (slot, pending, account),
        Ok((_, Err(AttemptError::Invalid))) => return login_view(StatusCode::UNAUTHORIZED,
            r#"<p role="alert">Enrollment was not accepted. Check your code, username and password. If the code expired, the host operator can issue another before an owner exists.</p>"#, login.owner_mode()),
        _ => return login_view(StatusCode::SERVICE_UNAVAILABLE, OWNER_UNAVAILABLE, login.owner_mode()),
    };
    // Only the short publication transaction needs the existing durable
    // workspace writer. Once started it retains its permit and owned guard.
    let disk = app.disk.clone().lock_owned().await;
    if app.stopping.load(Ordering::Acquire) || *app.stop.borrow() {
        return login_view(StatusCode::SERVICE_UNAVAILABLE, OWNER_UNAVAILABLE, login.owner_mode());
    }
    let core = app.core.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _keep_slot = slot;
        let login = core.login.as_ref().ok_or(AttemptError::Unavailable)?;
        login.commit_owner(disk.owner_disk(), pending, account)
    }).await;
    match result {
        Ok(Ok(())) => Redirect::to("/login").into_response(),
        _ => login_view(StatusCode::SERVICE_UNAVAILABLE, OWNER_UNAVAILABLE, login.owner_mode()),
    }
}

async fn sign_in_owner(State(app): State<App>, headers: HeaderMap, Form(input): Form<OwnerCredentials>) -> Response {
    let Some(login) = &app.login else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if login.owner_mode() != Mode::Account {
        return login_view(StatusCode::CONFLICT, r#"<p role="alert">Owner sign-in is not configured.</p>"#, login.owner_mode());
    }
    let Some(slot) = login.owner_slot().await else {
        return login_view(StatusCode::TOO_MANY_REQUESTS, BUSY_AUTH, login.owner_mode());
    };
    let core = app.core.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _keep_slot = slot;
        let login = core.login.as_ref().ok_or(AttemptError::Unavailable)?;
        login.attempt_password(&input.username, &input.password, &headers)
    }).await;
    match result {
        Ok(Ok(cookie)) => ([("set-cookie", cookie)], Redirect::to("/")).into_response(),
        Ok(Err(AttemptError::Invalid)) => login_view(StatusCode::UNAUTHORIZED,
            r#"<p role="alert">Username or password not accepted.</p>"#, login.owner_mode()),
        _ => login_view(StatusCode::SERVICE_UNAVAILABLE, OWNER_UNAVAILABLE, login.owner_mode()),
    }
}

const INVALID_LOGIN: &str = r#"<p role="alert">The workspace access key is incorrect.</p>"#;

async fn sign_out(State(app): State<App>, headers: HeaderMap) -> Response {
    let Some(login) = &app.login else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        [("set-cookie", login.revoke(&headers))],
        Redirect::to("/login"),
    )
        .into_response()
}
async fn script() -> impl IntoResponse {
    (
        [("content-type", "text/javascript; charset=utf-8")],
        format!(
            "{}\n{}\n{}",
            include_str!("../../assets/web-message-renderer.js"),
            include_str!("../../assets/workspace.js"),
            include_str!("../../assets/workspace-configuration.js"),
        ),
    )
}
async fn styles() -> impl IntoResponse {
    (
        [("content-type", "text/css; charset=utf-8")],
        include_str!("../../assets/workspace.css"),
    )
}

struct ImageBudget {
    max_file: usize,
    max_total: usize,
}

fn image_budget(transport: crate::backend::Transport) -> ImageBudget {
    use crate::backend::Transport;
    let wire = match transport {
        Transport::Acp => crate::acp::STDIO_FRAME_MAX_BYTES,
        Transport::OpenCodeNative => MAX_TURN_BODY,
    };
    // Convert the available Base64 budget to source bytes. Each image can add
    // up to two padding bytes, independently of the other images.
    let max_total = ((wire - IMAGE_WIRE_HEADROOM) / 4 * 3) - (MAX_IMAGES * 2);
    let max_file = match transport {
        Transport::Acp => max_total,
        Transport::OpenCodeNative => crate::native_client::IMAGE_BASE64_MAX_BYTES / 4 * 3,
    };
    ImageBudget {
        max_file,
        max_total,
    }
}

fn workspace_image_budget(
    bridge: &Bridge,
    id: Option<Uuid>,
    home: Option<&WorkspaceHomeLink>,
    backend: Option<&str>,
) -> ImageBudget {
    // A backend lookup error must not cause us to advertise the looser budget.
    image_budget(
        bridge
            .workspace_transport(id, home, backend)
            .unwrap_or(crate::backend::Transport::Acp),
    )
}

fn image_options(
    bridge: &Bridge,
    id: Option<Uuid>,
    home: Option<&WorkspaceHomeLink>,
    backend: Option<&str>,
) -> Value {
    let limits = &bridge.config["web"]["attachments"];
    if limits["enabled"] != true {
        return Value::Null;
    }
    let budget = workspace_image_budget(bridge, id, home, backend);
    json!({
        "maxFiles": limits["maxFilesPerMessage"].as_u64().unwrap_or(1).min(MAX_IMAGES as u64),
        "maxBytes": limits["maxFileBytes"].as_u64().unwrap_or(MAX_IMAGE_FILE_BYTES as u64)
            .min(MAX_IMAGE_FILE_BYTES as u64).min(budget.max_file as u64),
        "maxTotalBytes": budget.max_total,
        "mimeTypes": crate::config::strings(limits, "allowedMimeTypes").into_iter()
            .filter(|mime| matches!(mime.as_str(), "image/jpeg" | "image/png" | "image/webp"))
            .collect::<Vec<_>>(),
    })
}

async fn workspace(State(app): State<App>) -> Json<Value> {
    let agent_options: BTreeMap<_, _> = app
        .agents
        .iter()
        .map(|(id, bridge)| {
            (
                id,
                json!({"images": image_options(bridge, None, None, None)}),
            )
        })
        .collect();
    Json(
        json!({"agents": app.agents.keys().collect::<Vec<_>>(), "agentOptions": agent_options, "scope":"private workspace", "setupOnly": app.config.setup_only()}),
    )
}

fn configuration_failure(error: super::configuration::Failure) -> Error {
    use super::configuration::Failure::*;
    match error {
        Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            "Configuration is unavailable. Reload before retrying and check the private gateway manifest on the host.",
        ),
        Changed => (
            StatusCode::CONFLICT,
            "The gateway manifest changed. Reload settings before saving.",
        ),
        UnknownAgent => (
            StatusCode::NOT_FOUND,
            "The agent is not configured for this workspace.",
        ),
        InvalidField => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "One or more configuration fields are invalid or managed on the host.",
        ),
        AttachmentRange(message) | CooldownField(message) => (StatusCode::UNPROCESSABLE_ENTITY, message),
        InvalidGateway => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Gateway validation failed. Check connector credentials, allowed users and listener settings on the host.",
        ),
        InvalidBackend => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "This backend is not ready. Check its host configuration and executable.",
        ),
    }
}

const EDITOR_DISABLED: Error = (
    StatusCode::NOT_FOUND,
    "Gateway configuration is not available in this workspace.",
);

/// Pair the direct-chat journal identity with its persisted ACP backend,
/// which is independent of the currently configured default for new chats.
fn network_candidate(app: &Core, doc: &Document, agent: &str) -> Option<(Uuid, String)> {
    let chat = direct_chat(doc, agent)?;
    if chat.backend.is_some() {
        return None;
    }
    let bridge = app.agents.get(agent)?;
    let execution = bridge
        .workspace_execution(Some(chat.id), chat.home_link.as_ref(), None)
        .ok()?;
    if execution.home_link.is_some()
        || !matches!(execution.backend.as_str(), "codex" | "opencode")
        || execution.transport != crate::backend::Transport::Acp
        || !matches!(execution.binding, crate::runtime::WorkspaceBinding::Saved)
    {
        return None;
    }
    Some((chat.id, execution.backend))
}

async fn network_candidates(app: &App, value: &mut Value) -> Result<(), Error> {
    if !cfg!(feature = "agent-network") {
        return Ok(());
    }
    let source = app.clone();
    let peers = app
        .journal(move |doc| {
            let peers = source
                .agents
                .keys()
                .filter_map(|agent| {
                    let (conversation, backend) = network_candidate(&source, doc, agent)?;
                    Some(json!({"agent":agent,"conversation":conversation,"backend":backend}))
                })
                .collect::<Vec<_>>();
            Ok((peers, false))
        })
        .await?;
    value["agentNetwork"]["candidates"] = json!(peers);
    Ok(())
}

fn decorate_connector_health(app: &App, value: &mut Value) {
    for agent in value["agents"].as_array_mut().into_iter().flatten() {
        let Some(bridge) = agent["id"].as_str().and_then(|id| app.agents.get(id)) else {
            continue;
        };
        for connector in agent["connectors"].as_array_mut().into_iter().flatten() {
            let Some(id) = connector["id"].as_str() else {
                continue;
            };
            // A signed-in browser inherently proves Workspace access, not a
            // model provider turn or the external legacy Web connector.
            let live = if id == "web" {
                json!({"state":"workspace_available","connectionVerified":true})
            } else {
                bridge.connector_health(id)
            };
            connector["connectionVerified"] = live["connectionVerified"].clone();
            connector["liveStatus"] = live;
        }
    }
}

fn decorate_telegram_controls(app: &App, value: &mut Value) {
    if value["telegramLiveApplyEnrolled"] != true {
        return;
    }
    for agent in value["agents"].as_array_mut().into_iter().flatten() {
        if let Some(control) = agent["id"]
            .as_str()
            .and_then(|id| app.telegram_controls.get(id))
        {
            agent["telegramLiveApply"] = json!(control.status());
        } else {
            agent["telegramCredentialWriteAllowed"] = false.into();
        }
    }
}

fn credential_owner(app: &App, headers: &HeaderMap) -> bool {
    app.login.as_ref().is_some_and(|login| login.owner_admitted(headers))
}

fn decorate_credential_owner(app: &App, headers: &HeaderMap, value: &mut Value) {
    value["credentialOwnerSession"] = credential_owner(app,headers).into();
    app.decorate_model_reply(value);
}

async fn gateway_configuration(State(app): State<App>, headers: HeaderMap) -> Api<Json<Value>> {
    let editor = app.editor.clone().ok_or(EDITOR_DISABLED)?;
    let mut value = tokio::task::spawn_blocking(move || editor.get())
        .await
        .map_err(|_| STORAGE)?
        .map_err(configuration_failure)?;
    network_candidates(&app, &mut value).await?;
    decorate_connector_health(&app, &mut value);
    decorate_telegram_controls(&app, &mut value);
    decorate_credential_owner(&app,&headers,&mut value);
    Ok(Json(value))
}

/// Read only the process-local observations. Recheck the same owner and
/// enrollment through the configuration editor; no provider call or edit.
async fn gateway_live_connector_status(State(app): State<App>) -> Api<Json<Value>> {
    let editor = app.editor.clone().ok_or(EDITOR_DISABLED)?;
    let mut value = tokio::task::spawn_blocking(move || editor.get())
        .await
        .map_err(|_| STORAGE)?
        .map_err(configuration_failure)?;
    decorate_connector_health(&app, &mut value);
    decorate_telegram_controls(&app, &mut value);
    let agents: Vec<_> = value["agents"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|agent| {
            let connectors: Vec<_> = agent["connectors"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|connector| json!({"id":connector["id"],"liveStatus":connector["liveStatus"]}))
                .collect();
            let mut row = json!({"id":agent["id"],"connectors":connectors});
            if let Some(control) = agent.get("telegramLiveApply") {
                row["telegramLiveApply"] = control.clone();
            }
            row
        })
        .collect();
    Ok(Json(json!({"revision":value["revision"],"agents":agents})))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WebSetupCompletion {
    revision:String,
    backend:String,
    selection:String,
    harness:Option<super::setup_web::HarnessInput>,
}

async fn complete_web_setup(
    State(app):State<App>, headers:HeaderMap, input:std::result::Result<Json<WebSetupCompletion>,axum::extract::rejection::JsonRejection>,
)->Api<Json<Value>>{
    if !credential_owner(&app,&headers){
        return Err((StatusCode::FORBIDDEN,"Sign in with the enrolled owner account to complete setup."));
    }
    if app.stopping.load(Ordering::SeqCst) { return Err(STOPPING); }
    if !app.config.setup_only() || !app.agents.is_empty() {
        return Err((StatusCode::UNPROCESSABLE_ENTITY,"This Workspace is already configured."));
    }
    let Json(input)=input.map_err(|_|(StatusCode::UNPROCESSABLE_ENTITY,"Invalid backend setup settings."))?;
    let editor=app.editor.clone().ok_or(EDITOR_DISABLED)?;
    let mut value=tokio::task::spawn_blocking(move ||
        editor.complete_web_setup(&input.revision,&input.backend,&input.selection,input.harness))
        .await.map_err(|_|STORAGE)?.map_err(configuration_failure)?;
    // The response remains the setup-only view. No active Bridge is added.
    decorate_credential_owner(&app,&headers,&mut value);
    Ok(Json(value))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WebSetupDiscard {revision:String}
async fn discard_web_setup(State(app):State<App>, headers:HeaderMap, Json(input):Json<WebSetupDiscard>)->Api<Json<Value>> {
    if !credential_owner(&app,&headers){return Err((StatusCode::FORBIDDEN,"Sign in with the enrolled owner account to discard setup."));}
    if app.stopping.load(Ordering::SeqCst){return Err(STOPPING);}
    if !app.config.setup_only() || !app.agents.is_empty(){return Err((StatusCode::UNPROCESSABLE_ENTITY,"This Workspace is already configured."));}
    let editor=app.editor.clone().ok_or(EDITOR_DISABLED)?;
    let mut value=tokio::task::spawn_blocking(move||editor.discard_web_setup(&input.revision)).await.map_err(|_|STORAGE)?.map_err(configuration_failure)?;
    decorate_credential_owner(&app,&headers,&mut value);Ok(Json(value))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelReplacementInput{agent:String,revision:String,selection:String,harness:super::setup_web::HarnessInput,confirmed:bool}
async fn stage_model_replacement(State(app):State<App>,headers:HeaderMap,input:std::result::Result<Json<ModelReplacementInput>,axum::extract::rejection::JsonRejection>)->Api<Json<Value>>{
    if !credential_owner(&app,&headers){return Err((StatusCode::FORBIDDEN,"Sign in with the enrolled owner account to replace the model profile."));}
    let Json(input)=input.map_err(|_|(StatusCode::UNPROCESSABLE_ENTITY,"Invalid model replacement settings."))?;
    if !input.confirmed || input.agent!="local" || app.config.setup_only(){return Err((StatusCode::UNPROCESSABLE_ENTITY,"Confirm a new dedicated model profile for this Workspace agent."));}
    let editor=app.editor.clone().ok_or(EDITOR_DISABLED)?;
    let admission=app.cooldowns.get(&input.agent).ok_or(NOT_FOUND)?.clone();
    let owned=app.clone();
    // The owned operation retains send admission across the journal snapshot
    // and durable publication, even if the browser request disconnects.
    let mut value=tokio::spawn(async move{
        let _admission=admission.lock().await;
        if owned.stopping.load(Ordering::SeqCst){return Err(STOPPING);}
        if owned.model_replacement_pending(&input.agent){return Err(MODEL_PROFILE_PENDING);}
        let agent=input.agent.clone();
        let previous=owned.journal_with(move|doc,tx|{
            if !tx.running().map_err(storage)?.is_empty(){return Err(CONFLICT);}
            Ok((direct_chat(doc,&agent).map(|row|row.id),false))
        }).await?;
        tokio::task::spawn_blocking(move||editor.stage_model_replacement(&input.agent,&input.revision,&input.selection,input.harness,previous)).await.map_err(|_|STORAGE)?.map_err(configuration_failure)
    }).await.map_err(|_|STORAGE)??;
    decorate_credential_owner(&app,&headers,&mut value);Ok(Json(value))
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelReplacementCancel{revision:String}
async fn cancel_model_replacement(State(app):State<App>,headers:HeaderMap,Json(input):Json<ModelReplacementCancel>)->Api<Json<Value>>{
    if !credential_owner(&app,&headers){return Err((StatusCode::FORBIDDEN,"Sign in with the enrolled owner account to cancel the saved model profile."));}
    let editor=app.editor.clone().ok_or(EDITOR_DISABLED)?;
    let admission=app.cooldowns.get("local").ok_or(NOT_FOUND)?.clone();
    let owned=app.clone();
    let mut value=tokio::spawn(async move{
        let _admission=admission.lock().await;
        if owned.stopping.load(Ordering::SeqCst){return Err(STOPPING);}
        tokio::task::spawn_blocking(move||editor.cancel_model_replacement(&input.revision)).await.map_err(|_|STORAGE)?.map_err(configuration_failure)
    }).await.map_err(|_|STORAGE)??;
    decorate_credential_owner(&app,&headers,&mut value);Ok(Json(value))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectorCredentialStage {
    agent: String,
    connector: String,
    revision: String,
    values: serde_json::Map<String,Value>,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectorCredentialTest {
    agent: String,
    connector: String,
    revision: String,
}

const CREDENTIAL_OWNER_REQUIRED: Error = (
    StatusCode::FORBIDDEN,
    "Sign in with the enrolled owner account to set up connector credentials.",
);

async fn stage_connector_credentials(
    State(app): State<App>, headers: HeaderMap,
    input: std::result::Result<Json<ConnectorCredentialStage>, axum::extract::rejection::JsonRejection>,
) -> Api<Json<Value>> {
    if !credential_owner(&app,&headers) { return Err(CREDENTIAL_OWNER_REQUIRED); }
    if app.stopping.load(Ordering::SeqCst) { return Err(STOPPING); }
    let Json(input) = input.map_err(|_| (StatusCode::UNPROCESSABLE_ENTITY,"Invalid connector credential request"))?;
    let editor = app.editor.clone().ok_or(EDITOR_DISABLED)?;
    let mut value = tokio::task::spawn_blocking(move || editor.stage_connector_credentials(
        &input.agent,&input.connector,&input.revision,input.values
    )).await.map_err(|_| STORAGE)?.map_err(configuration_failure)?;
    network_candidates(&app,&mut value).await?;
    decorate_connector_health(&app,&mut value);
    decorate_telegram_controls(&app,&mut value);
    decorate_credential_owner(&app,&headers,&mut value);
    Ok(Json(value))
}

async fn test_connector_credentials(
    State(app): State<App>, headers: HeaderMap,
    Json(input): Json<ConnectorCredentialTest>,
) -> Api<Json<Value>> {
    if !credential_owner(&app,&headers) { return Err(CREDENTIAL_OWNER_REQUIRED); }
    if app.stopping.load(Ordering::SeqCst) { return Err(STOPPING); }
    let editor=app.editor.clone().ok_or(EDITOR_DISABLED)?;
    let _slot=editor.credential_slot().ok_or((StatusCode::TOO_MANY_REQUESTS,"Another credential check is running. Retry shortly."))?;
    let snapshot=editor.clone();
    let agent=input.agent.clone();
    let connector=input.connector.clone();
    let revision=input.revision.clone();
    let probe=tokio::task::spawn_blocking(move || snapshot.connector_probe(&agent,&connector,&revision))
        .await.map_err(|_| STORAGE)?.map_err(configuration_failure)?;
    #[cfg(test)]
    let result=if let Some(origin)=app.credential_fixture_origin.as_deref() {
        probe.verify_fixture(origin).await
    } else { probe.verify().await };
    #[cfg(not(test))]
    let result=probe.verify().await;
    if app.stopping.load(Ordering::SeqCst) { return Err(STOPPING); }
    if !credential_owner(&app,&headers) { return Err(CREDENTIAL_OWNER_REQUIRED); }
    let record=editor.clone();
    tokio::task::spawn_blocking(move || record.record_connector_authentication(&input.agent,&input.connector,&input.revision,result))
        .await.map_err(|_| STORAGE)?.map_err(configuration_failure)?;
    Ok(Json(json!({"status":result,"source":"saved_manifest","consumerStarted":false,"readyToEnable":result.can_enable()})))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TelegramProbe {
    agent: String,
    revision: String,
}

async fn test_telegram_configuration(
    State(app): State<App>,
    Json(input): Json<TelegramProbe>,
) -> Api<Json<Value>> {
    if app.stopping.load(Ordering::SeqCst) {
        return Err(STOPPING);
    }
    let editor = app.editor.clone().ok_or(EDITOR_DISABLED)?;
    let check = editor.clone();
    let agent = input.agent.clone();
    let revision = input.revision.clone();
    let token = tokio::task::spawn_blocking(move || check.telegram_probe_token(&agent, &revision))
        .await
        .map_err(|_| STORAGE)?
        .map_err(configuration_failure)?;
    let status = crate::connectors::http::test_telegram_readiness(&token).await;
    // Do not label newer settings with a test of an older credential.
    tokio::task::spawn_blocking(move || editor.telegram_probe_token(&input.agent, &input.revision))
        .await
        .map_err(|_| STORAGE)?
        .map_err(configuration_failure)?;
    Ok(Json(
        json!({"source":"saved_manifest","status":status,"consumerStarted":false}),
    ))
}

async fn apply_telegram_configuration(
    State(app): State<App>,
    Json(input): Json<TelegramProbe>,
) -> Api<Json<Value>> {
    if app.stopping.load(Ordering::SeqCst) {
        return Err(STOPPING);
    }
    let editor = app.editor.clone().ok_or(EDITOR_DISABLED)?;
    let control = app.telegram_controls.get(&input.agent).cloned().ok_or((
        StatusCode::NOT_FOUND,
        "Live Telegram apply is not enrolled for this running connector.",
    ))?;
    let bridge = app.agents.get(&input.agent).ok_or((
        StatusCode::NOT_FOUND,
        "The agent is not configured for this workspace.",
    ))?;
    let policy = bridge.config["telegram"].clone();
    let checker = editor.clone();
    let agent = input.agent.clone();
    let revision = input.revision.clone();
    let current = policy.clone();
    let token = tokio::task::spawn_blocking(move || {
        checker.telegram_apply_candidate(&agent, &revision, &current)
    })
    .await
    .map_err(|_| STORAGE)?
    .map_err(configuration_failure)?;
    // The request body holds only the enrolled agent and revision. The
    // running consumer owns the handoff if the browser disconnects.
    let still_current = Arc::new(move || {
        editor
            .telegram_apply_candidate(&input.agent, &input.revision, &policy)
            .is_ok()
    });
    let outcome = control.apply_saved(token, still_current).await;
    Ok(Json(
        json!({"outcome":outcome,"connection":control.status(),"source":"saved_manifest"}),
    ))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TelegramRotation {
    agent: String,
    revision: String,
    token: String,
}

async fn rotate_telegram_configuration(
    State(app): State<App>,
    input: std::result::Result<Json<TelegramRotation>, axum::extract::rejection::JsonRejection>,
) -> Api<Json<Value>> {
    let Json(input) = input.map_err(|_| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Invalid Telegram credential request",
        )
    })?;
    if app.stopping.load(Ordering::SeqCst) {
        return Err(STOPPING);
    }
    let editor = app.editor.clone().ok_or(EDITOR_DISABLED)?;
    let control = app.telegram_controls.get(&input.agent).cloned().ok_or((
        StatusCode::NOT_FOUND,
        "Live Telegram apply is not enrolled for this running connector.",
    ))?;
    let bridge = app.agents.get(&input.agent).ok_or((
        StatusCode::NOT_FOUND,
        "The agent is not configured for this workspace.",
    ))?;
    let policy = bridge.config["telegram"].clone();
    let check_editor = editor.clone();
    let check_agent = input.agent.clone();
    let check_revision = input.revision.clone();
    let check_token = input.token.clone();
    let check_policy = policy.clone();
    tokio::task::spawn_blocking(move || {
        check_editor.validate_telegram_rotation(
            &check_agent,
            &check_revision,
            &check_policy,
            &check_token,
        )
    })
    .await
    .map_err(|_| STORAGE)?
    .map_err(configuration_failure)?;
    let current_editor = editor.clone();
    let current_agent = input.agent.clone();
    let current_revision = input.revision.clone();
    let current_policy = policy.clone();
    let current_token = input.token.clone();
    let still_current = Arc::new(move || {
        current_editor
            .validate_telegram_rotation(
                &current_agent,
                &current_revision,
                &current_policy,
                &current_token,
            )
            .is_ok()
    });
    let publish_token = input.token.clone();
    let publish = Box::new(move || {
        editor.publish_telegram_rotation(&input.agent, &input.revision, &policy, &publish_token)
    });
    let outcome = control.apply_new(input.token, still_current, publish).await;
    Ok(Json(
        json!({"outcome":outcome,"connection":control.status(),"source":"owner_credential_rotation"}),
    ))
}

async fn save_gateway_configuration(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<super::configuration::Change>,
) -> Api<Json<Value>> {
    if app.stopping.load(Ordering::SeqCst) {
        return Err(STOPPING);
    }
    let editor = app.editor.clone().ok_or(EDITOR_DISABLED)?;
    if let super::configuration::Change::Connector { agent, connector, values, .. } = &input {
        if values.get("enabled") == Some(&Value::Bool(true)) && editor.credential_enrolled(agent,connector)
            && !credential_owner(&app,&headers) {
            return Err(CREDENTIAL_OWNER_REQUIRED);
        }
    }

    if let super::configuration::Change::AgentNetwork { network, .. } = &input
        && network.enabled
    {
        let peers = network.peers.clone();
        let source = app.clone();
        let valid = app
            .journal(move |doc| {
                Ok((
                    peers.iter().all(|peer| {
                        network_candidate(&source, doc, &peer.agent).is_some_and(
                            |(chat, backend)| chat == peer.conversation && backend == peer.backend,
                        )
                    }),
                    false,
                ))
            })
            .await?;
        if !valid {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "Agent Network peers must use current private Workspace chats.",
            ));
        }
    }
    let mut value = tokio::task::spawn_blocking(move || editor.save(input))
        .await
        .map_err(|_| STORAGE)?
        .map_err(configuration_failure)?;
    network_candidates(&app, &mut value).await?;
    decorate_connector_health(&app, &mut value);
    decorate_telegram_controls(&app, &mut value);
    decorate_credential_owner(&app,&headers,&mut value);
    Ok(Json(value))
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Settings {
    revision: u64,
    #[serde(deserialize_with = "required_agent")]
    default_agent: Option<String>,
    show_live_progress: bool,
}

fn required_agent<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<String>, D::Error> {
    Option::deserialize(input)
}

async fn settings(State(app): State<App>) -> Api<Json<Settings>> {
    app.journal(|doc| Ok((Json(doc.settings.clone()), false)))
        .await
}

async fn save_settings(State(app): State<App>, Json(input): Json<Settings>) -> Api<Json<Settings>> {
    if input
        .default_agent
        .as_ref()
        .is_some_and(|id| !app.agents.contains_key(id))
    {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "Choose an available workspace agent",
        ));
    }
    app.journal(move |doc| {
        if input.revision != doc.settings.revision {
            return Err(CONFLICT);
        }
        let changed = input.default_agent != doc.settings.default_agent
            || input.show_live_progress != doc.settings.show_live_progress;
        if changed {
            doc.settings = Settings {
                revision: input.revision.checked_add(1).ok_or(STORAGE)?,
                ..input
            };
        }
        Ok((Json(doc.settings.clone()), changed))
    })
    .await
}

async fn list(State(app): State<App>) -> Api<Json<Vec<Value>>> {
    let agents = app.agents.clone();
    app.journal(move |doc| {
        let direct: BTreeSet<_> = agents
            .keys()
            .filter_map(|agent| direct_chat(doc, agent).map(|row| row.id))
            .collect();
        Ok((
            Json(
                doc.conversations
                    .iter()
                    .rev()
                    .filter(|row| agents.contains_key(&row.agent) && !direct.contains(&row.id))
                    .map(summary)
                    .collect(),
            ),
            false,
        ))
    })
    .await
}

async fn attention(State(app): State<App>, headers: HeaderMap) -> Api<Json<Vec<Value>>> {
    if !app.config.tool_approvals {
        return Ok(Json(Vec::new()));
    }
    let active = {
        let workers = app.turns.lock().unwrap();
        workers
            .active
            .iter()
            .filter(|(id, _)| !workers.pending.contains_key(*id))
            .map(|(id, sink)| (*id, sink.clone()))
            .collect::<Vec<_>>()
    };
    let mut pending = BTreeSet::new();
    for (turn, sink) in active {
        if sink.pending_approval_count().await > 0 {
            pending.insert(turn);
        }
    }
    if pending.is_empty() {
        return Ok(Json(Vec::new()));
    }

    // The live registry is bounded by MAX_ACTIVE. Consult the journal once
    // to confirm those requests still belong to exact, current direct chats.
    let agents = app.agents.clone();
    let eligible = app
        .journal_with(move |doc, tx| {
            let mut rows = Vec::new();
            for turn in tx.running().map_err(storage)? {
                if !pending.contains(&turn.id) {
                    continue;
                }
                if let Some(row) = doc.conversations.iter().find(|row| {
                    row.id == turn.conversation
                        && agents.contains_key(&row.agent)
                        && direct_chat(doc, &row.agent).is_some_and(|direct| direct.id == row.id)
                }) {
                    rows.push((turn.id, row.id, row.agent.clone()));
                }
            }
            Ok((rows, false))
        })
        .await?;

    let mut rows = Vec::new();
    for (turn, conversation, agent) in eligible {
        if let Some(sink) = app.progress(turn) {
            let count = sink.pending_approval_count().await;
            if count > 0 {
                rows.push(json!({"agent": agent, "conversation": conversation, "count": count}));
            }
        }
    }
    if app
        .login
        .as_ref()
        .is_some_and(|login| !login.admitted(&headers))
    {
        return Err((
            StatusCode::UNAUTHORIZED,
            "Sign in at /login, then refresh the workspace",
        ));
    }
    Ok(Json(rows))
}

// Rows are in creation order. Legacy writes that could change this selection are
// no longer exposed. Keeping the chosen row's UUID preserves its ACP binding.
fn direct_chat<'a>(doc: &'a Document, agent: &str) -> Option<&'a Conversation> {
    doc.conversations
        .iter()
        .rev()
        .find(|row| row.agent == agent && !row.archived)
}

/// Stopped-host model replacement shares the direct-chat selection and
/// private journal admission with the browser. No history is written.
pub(super) fn with_stopped_model_conversation<T>(
    config: &Config,
    f: impl FnOnce(Option<Uuid>) -> Result<T>,
) -> Result<T> {
    let disk = Disk::open(config.directory(), JOURNAL, MAX_JOURNAL)?;
    super::login::check_verifier_metadata(config.directory())?;
    ensure!(super::owner::read(&disk)?.is_some(), "First-owner enrollment required");
    Store::with_stopped_snapshot(disk, config.directory(), &config.owner, |doc| {
        f(doc.and_then(|doc| direct_chat(doc, "local")).map(|row| row.id))
    })
}

async fn chat(
    State(app): State<App>,
    Path(agent): Path<String>,
    headers: HeaderMap,
) -> Api<Response> {
    let catalog_bridge = app.agents.get(&agent).ok_or(NOT_FOUND)?;
    let bridge = catalog_bridge.clone();
    let config = app.config.clone();
    let replacement_pending=app.model_replacement_pending(&agent);
    let Json(mut row) = detail(&app, move |doc, tx| {
        let existing = direct_chat(doc, &agent);
        let (mut value, latest) = if let Some(row) = existing {
            conversation_detail(tx, row)?
        } else {
            (
                json!({"id": null, "agent": agent, "title": agent, "archived": false,
                "revision": 0, "turns": [], "before": null}),
                None,
            )
        };
        let id = existing.map(|row| row.id);
        let home = existing.and_then(|row| row.home_link.as_ref());
        let backend = existing.and_then(|row| row.backend.as_deref());
        if home.is_none() {
            let choices = config.approved_backend_choices(&agent);
            if !choices.is_empty() {
                value["backendChoices"] = json!(choices.iter().map(|id| {
                    let (available, launcher_status) = bridge.workspace_backend_choice_status(id);
                    json!({"id": id, "available": available, "launcherStatus": launcher_status})
                }).collect::<Vec<_>>());
            }
        }
        let generated=&bridge.config["acp"]["backends"]["soulsteads"];
        let prior_model=crate::backend::harness_generated::Generated::replacement_blocks(generated,id).unwrap_or(false);
        if replacement_pending || prior_model {
            value["imageLimits"]=Value::Null;
            value["executionContext"]=json!({"backend":"soulsteads","binding":"unverified","backendChoiceUnavailable":true,
                "modelProfilePending":replacement_pending,"modelProfileRequiresNewChat":prior_model});
        } else if let Some(backend) = backend
            && (!config.approves_backend(&agent, backend)
                || !bridge.workspace_backend_choice_available(backend)
                || !bridge
                    .workspace_execution(id, home, Some(backend))
                    .is_ok_and(|execution| {
                        !matches!(
                            execution.binding,
                            crate::runtime::WorkspaceBinding::Unverified
                        )
                    }))
        {
            value["imageLimits"] = Value::Null;
            value["executionContext"] =
                json!({"backend":backend,"binding":"unverified","backendChoiceUnavailable":true});
        } else {
            value["imageLimits"] = image_options(&bridge, id, home, backend);
            value["executionContext"] = execution::view(&bridge, id, home, backend);
        }
        if generated.get(crate::backend::harness_generated::FIELD).is_some() && value["executionContext"]["backend"]=="soulsteads" {value["generatedModelProfile"]=true.into();}
        Ok((value, latest))
    })
    .await?;

    let context = &row["executionContext"];
    if context["binding"] == "saved"
        && context["homeLink"].is_null()
        && let Some(id) = row["id"].as_str().and_then(|id| Uuid::parse_str(id).ok())
        && let Some(backend) = context["backend"].as_str()
    {
        let commands = catalog_bridge
            .workspace_command_catalog(id, backend, execution::command_catalog)
            .await;
        if !commands.is_empty() {
            row["nativeCommands"] = json!(commands);
        }
    }

    // Admission revisions can stay the same while a turn settles or its live
    // progress, tools, cancellation, or approvals change. Validate the exact
    // authenticated representation, not the revision. The guard keeps no-store.
    let body = serde_json::to_vec(&row).map_err(|_| STORAGE)?;
    let tag = format!("\"{:x}\"", Sha256::digest(&body));
    let matches = headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|value| value == "*" || value.strip_prefix("W/").unwrap_or(value) == tag);
    let mut response = if matches {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(header::CONTENT_TYPE, "application/json")], body).into_response()
    };
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&tag).expect("a quoted hex digest is a valid header value"),
    );
    Ok(response)
}

const BACKEND_CHOICE_DENIED: Error = (
    StatusCode::UNPROCESSABLE_ENTITY,
    "Choose an existing host-approved Workspace backend.",
);
const BACKEND_CHOICE_REVOKED: Error = (
    StatusCode::FAILED_DEPENDENCY,
    "Message not sent. This chat's selected backend is no longer approved or available. Restore its configuration or explicitly start a new approved chat; history is retained.",
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewBackendChat {
    conversation: Option<Uuid>,
    revision: u64,
    backend: String,
    archive_previous: bool,
}

async fn new_backend_chat(
    State(app): State<App>,
    Path(agent): Path<String>,
    Json(input): Json<NewBackendChat>,
) -> Api<Json<Value>> {
    let bridge = app.agents.get(&agent).ok_or(NOT_FOUND)?.clone();
    let config = app.config.clone();
    if app.model_replacement_pending(&agent){return Err(MODEL_PROFILE_PENDING);}
    if !config.approves_backend(&agent, &input.backend) {
        return Err(BACKEND_CHOICE_DENIED);
    }
    if !bridge.workspace_backend_choice_available(&input.backend) {
        return Err(BACKEND_CHOICE_REVOKED);
    }
    // Keep journal admission and its post-commit retirement alive even if
    // the request is dropped. Nothing is retired until the archive is durable.
    let cooldown = app.cooldowns.get(&agent).ok_or(NOT_FOUND)?.clone();
    tokio::spawn(async move {
        let _admission = cooldown.lock().await;
        if app.model_replacement_pending(&agent){return Err(MODEL_PROFILE_PENDING);}
        let previous_id = input.conversation;
        let previous_agent = agent.clone();
        let checked_bridge = bridge.clone();
        let result = app.journal_with(move |doc, tx| {
            let previous = direct_chat(doc, &agent);
            if previous.map(|row| row.id) != input.conversation
                || previous.map_or(0, |row| row.revision) != input.revision
                || previous.is_some_and(|row| row.home_link.is_some() || !input.archive_previous)
                || tx.running().map_err(storage)?.iter().any(|turn| Some(turn.conversation) == input.conversation) {
                return Err(CONFLICT);
            }
            if !checked_bridge.workspace_backend_choice_available(&input.backend) {
                return Err(BACKEND_CHOICE_REVOKED);
            }
            if doc.conversations.len() >= MAX_SESSIONS {
                return Err((StatusCode::CONFLICT, "Workspace conversation limit reached"));
            }
            let revision = input.revision.checked_add(1).ok_or(STORAGE)?;
            if let Some(id) = input.conversation {
                doc.conversations.iter_mut().find(|row| row.id == id).ok_or(STORAGE)?.archived = true;
            }
            let row = Conversation { id: Uuid::new_v4(), title: agent.clone(), agent,
                archived:false, revision, creation:None, home_link:None, backend:Some(input.backend) };
            let result = summary(&row);
            doc.conversations.push(row);
            Ok((Json(result), true))
        }).await;
        if let Some(id) = previous_id {
            // Re-read on a storage error: a response may be lost after commit.
            // A stale or refused archive is never authority to retire a client.
            let archived = if result.is_ok() {
                true
            } else if result.as_ref().err().is_some_and(|err| *err == STORAGE) {
                app.journal(move |doc| Ok((doc.conversations.iter().any(|row| row.id == id && row.agent == previous_agent && row.archived), false))).await.unwrap_or(false)
            } else {
                false
            };
            if archived && bridge.retire_archived_workspace(id).await.is_err() {
                // Keep the exact owned handle for retry on uncertainty; do not
                // discard its mapping, replay a turn or stop another client.
                tokio::spawn(async move {
                    for _ in 0..3 {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        if bridge.retire_archived_workspace(id).await.is_ok() {
                            return;
                        }
                    }
                    eprintln!("Archived Workspace transport retirement remains pending; retained for gateway shutdown");
                });
            }
        }
        result
    }).await.map_err(|_| STORAGE)?
}

const HOME_PREVIEW_UNAVAILABLE: Error =
    (StatusCode::FAILED_DEPENDENCY, crate::home_link::UNAVAILABLE);
const HOME_REVIEW_REQUIRED: Error = (StatusCode::CONFLICT, crate::home_link::REAPPROVE);
const HOME_DIFFERENT_APPROVAL: Error = (StatusCode::CONFLICT, crate::home_link::DIFFERENT_APPROVAL);
const HOME_MISSING_BINDING: Error = (StatusCode::CONFLICT, crate::home_link::BINDING);
const HOME_DIRECT_HISTORY: Error = (
    StatusCode::CONFLICT,
    "This chat already has history. Restore its original binding or configure a separate linked agent.",
);

async fn home_preview(State(app): State<App>, Path(agent): Path<String>) -> Api<Json<Value>> {
    use crate::runtime::WorkspaceHomeAttachment::*;
    let bridge = app.agents.get(&agent).ok_or(NOT_FOUND)?.clone();
    let mut preview = bridge
        .workspace_home_preview(&app.config.owner)
        .await
        .map_err(|_| HOME_PREVIEW_UNAVAILABLE)?;
    let owner = app.config.owner.clone();
    let attachment = app
        .journal_with(move |doc, tx| {
            let Some(row) = direct_chat(doc, &agent) else {
                return Ok((Ok(New), false));
            };
            let attachment = bridge
                .workspace_home_attachment(&owner, row.home_link.as_ref())
                .map_err(storage)?;
            let existing_direct_history = matches!(attachment, New) && has_direct_history(tx, row)?;
            Ok((
                if existing_direct_history {
                    Err(HOME_DIRECT_HISTORY)
                } else {
                    Ok(attachment)
                },
                false,
            ))
        })
        .await?;
    let (action, recovery) = match attachment {
        Ok(New) => (Some("link"), None),
        Ok(Reconnect) => (Some("reconnect"), None),
        Ok(Linked) => (None, None),
        Ok(ChangedApproval) => (
            None,
            Some((crate::home_link::DIFFERENT_APPROVAL, "separate-agent")),
        ),
        Ok(MissingBinding) => (None, Some((crate::home_link::BINDING, "restore-history"))),
        Err((_, message)) => (None, Some((message, "separate-agent"))),
    };
    if let Some((message, remedy)) = recovery {
        preview["message"] = message.into();
        preview["remedy"] = remedy.into();
    } else if matches!(attachment, Ok(Linked)) && preview["approved"] == true {
        preview["message"] = "The approved profile matches this linked chat.".into();
    }
    let action = action.filter(|_| preview["approved"] == true);
    preview["action"] = json!(action);
    if action.is_none() {
        preview["token"] = Value::Null;
    }
    Ok(Json(preview))
}

fn has_direct_history(tx: &Transaction<'_>, row: &Conversation) -> Api<bool> {
    Ok(row.home_link.is_none() && tx.has_turns(row.id).map_err(storage)?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HomeChange {
    conversation: Option<Uuid>,
    revision: u64,
    token: Option<String>,
}

async fn home_change(
    State(app): State<App>,
    Path(agent): Path<String>,
    Json(input): Json<HomeChange>,
) -> Api<StatusCode> {
    use crate::runtime::WorkspaceHomeAttachment::*;
    let bridge = app.agents.get(&agent).ok_or(NOT_FOUND)?.clone();
    let owner = app.config.owner.clone();
    if let Some(token) = input.token.as_deref() {
        let preview = bridge
            .workspace_home_preview(&owner)
            .await
            .map_err(|_| HOME_PREVIEW_UNAVAILABLE)?;
        if preview["approved"] != true || preview["token"] != token {
            return Err(HOME_REVIEW_REQUIRED);
        }
    }
    app.journal_with(move |doc, tx| {
        let row = direct_chat(doc, &agent);
        let current = row.map(|row| row.id);
        if row.is_some_and(|row| row.backend.is_some()) {
            return Err(HOME_DIRECT_HISTORY);
        }
        if input.conversation != current
            || input.revision != row.map_or(0, |row| row.revision)
            || tx
                .running()
                .map_err(storage)?
                .iter()
                .any(|turn| Some(turn.conversation) == current)
        {
            return Err(CONFLICT);
        }
        let previous = row.and_then(|row| row.home_link.as_ref());
        let selection = if let Some(approval) = input.token {
            match bridge
                .workspace_home_attachment(&owner, previous)
                .map_err(storage)?
            {
                ChangedApproval => return Err(HOME_DIFFERENT_APPROVAL),
                MissingBinding => return Err(HOME_MISSING_BINDING),
                Linked => return Err(CONFLICT),
                New | Reconnect => {}
            }
            if let Some(row) = row
                && has_direct_history(tx, row)?
            {
                return Err(HOME_DIRECT_HISTORY);
            }
            WorkspaceHomeLink {
                approval: Some(approval),
                state: HomeState::Active,
                binding: previous
                    .map_or(HomeBinding::Pending, |selection| selection.binding.clone()),
            }
        } else {
            let previous = previous
                .filter(|selection| selection.state == HomeState::Active)
                .ok_or(CONFLICT)?;
            WorkspaceHomeLink {
                state: HomeState::Detached,
                ..previous.clone()
            }
        };
        if current.is_none() && doc.conversations.len() >= MAX_SESSIONS {
            return Err((StatusCode::CONFLICT, "Workspace conversation limit reached"));
        }
        let revision = input.revision.checked_add(1).ok_or(STORAGE)?;
        if let Some(row) = doc
            .conversations
            .iter_mut()
            .find(|row| Some(row.id) == current)
        {
            row.revision = revision;
            row.home_link = Some(selection);
        } else {
            doc.conversations.push(Conversation {
                id: Uuid::new_v4(),
                title: agent.clone(),
                agent,
                archived: false,
                revision,
                creation: None,
                home_link: Some(selection),
                backend: None,
            });
        }
        Ok((StatusCode::NO_CONTENT, true))
    })
    .await
}

async fn open(State(app): State<App>, Path(id): Path<Uuid>) -> Api<Json<Value>> {
    let agents = app.agents.clone();
    detail(&app, move |doc, tx| {
        let row = doc
            .conversations
            .iter()
            .find(|row| row.id == id && agents.contains_key(&row.agent))
            .ok_or(NOT_FOUND)?;
        conversation_detail(tx, row)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryQuery {
    before: Uuid,
}

async fn older_turns(
    State(app): State<App>,
    Path(id): Path<Uuid>,
    Query(query): Query<HistoryQuery>,
) -> Api<Json<Value>> {
    let agents = app.agents.clone();
    let mut value = app
        .journal_with(move |doc, tx| {
            if !doc
                .conversations
                .iter()
                .any(|row| row.id == id && agents.contains_key(&row.agent))
            {
                return Err(NOT_FOUND);
            }
            let page = tx
                .page(id, Some(query.before))
                .map_err(storage)?
                .ok_or(NOT_FOUND)?;
            Ok((serde_json::to_value(page).map_err(|_| STORAGE)?, false))
        })
        .await?;
    let retained = app.turns.lock().unwrap().activity_turn_ids(id);
    mark_recent_activity(&mut value, &retained);
    Ok(Json(value))
}

async fn past_activity(
    State(app): State<App>,
    Path((id, turn)): Path<(Uuid, Uuid)>,
) -> Api<Json<Value>> {
    let agents = app.agents.clone();
    // Verify the turn belongs to this enabled conversation before consulting
    // the process-wide cache. No activity is stored in the journal.
    app.journal_with(move |doc, tx| {
        if !doc
            .conversations
            .iter()
            .any(|row| row.id == id && agents.contains_key(&row.agent))
            || !tx
                .get(turn)
                .map_err(storage)?
                .is_some_and(|row| row.conversation == id && row.state != TurnState::Running)
        {
            return Err(NOT_FOUND);
        }
        Ok(((), false))
    })
    .await?;
    let turns = app.turns.lock().unwrap();
    let activity = turns
        .recent_activity
        .iter()
        .find(|entry| entry.conversation == id && entry.turn == turn)
        .ok_or(NOT_FOUND)?;
    Ok(Json(activity.log.view()))
}

async fn recovery_context(app: &App, id: Uuid, turn: Uuid) -> Api<(String, u64)> {
    let disk = app.disk.lock().await;
    // The normal live read can settle pending turn results. This particular
    // inspection only reads the existing committed turn and conversation.
    let tx = disk.begin().map_err(storage)?;
    let doc = tx.load(&app.config.owner).map_err(storage)?;
    let row = doc
        .conversations
        .into_iter()
        .find(|row| {
            row.id == id
                && !row.archived
                && row.home_link.is_none()
                && row.backend.is_none()
                && app.agents.contains_key(&row.agent)
        })
        .ok_or(NOT_FOUND)?;
    if !app
        .config
        .goal_status(&row.agent)
        .is_some_and(|config| config.local_recovery_status)
        || !tx
            .page(id, None)
            .map_err(storage)?
            .and_then(|page| page.turns.into_iter().last())
            .is_some_and(|latest| latest.id == turn && latest.state == TurnState::Interrupted)
    {
        return Err(NOT_FOUND);
    }
    Ok((row.agent, row.revision))
}

fn recovery_binding(
    app: &App,
    id: Uuid,
    turn: Uuid,
) -> Option<(recovery::Binding, crate::goal_status::Projection)> {
    let turns = app.turns.lock().ok()?;
    let mut entries = turns
        .recent_activity
        .iter()
        .filter(|row| row.conversation == id && row.turn == turn);
    let entry = entries.next()?;
    if entries.next().is_some() {
        return None;
    }
    Some((entry.recovery.clone()?, entry.goal.clone()?))
}

async fn recovery_outcome(
    State(app): State<App>,
    Path((id, turn)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Api<Json<Option<recovery::Outcome>>> {
    let context = recovery_context(&app, id, turn).await?;
    let Some((binding, projection)) = recovery_binding(&app, id, turn) else {
        return Ok(Json(None));
    };
    let bridge = app.agents.get(&context.0).ok_or(NOT_FOUND)?;
    if bridge.workspace_recovery_entry(id).ok().flatten().as_ref() != Some(&binding.entry) {
        return Ok(Json(None));
    }
    let _probe = app.recovery_probe.try_acquire().map_err(|_| {
        (
            StatusCode::TOO_MANY_REQUESTS,
            "Another recovery status check is running",
        )
    })?;
    if app
        .login
        .as_ref()
        .is_some_and(|login| !login.admitted(&headers))
    {
        return Err((StatusCode::UNAUTHORIZED, "Workspace sign-in expired"));
    }
    let outcome = recovery::inspect(&binding, &projection).await;
    if recovery_context(&app, id, turn).await? != context
        || recovery_binding(&app, id, turn) != Some((binding.clone(), projection))
        || bridge.workspace_recovery_entry(id).ok().flatten().as_ref() != Some(&binding.entry)
    {
        return Ok(Json(None));
    }
    if app
        .login
        .as_ref()
        .is_some_and(|login| !login.admitted(&headers))
    {
        return Err((StatusCode::UNAUTHORIZED, "Workspace sign-in expired"));
    }
    if *app.stop.borrow() || app.stop.has_changed().is_err() {
        return Err((StatusCode::SERVICE_UNAVAILABLE, "Workspace is stopping"));
    }
    Ok(Json(outcome))
}

fn mark_recent_activity(value: &mut Value, retained: &[Uuid]) {
    let Some(rows) = value["turns"].as_array_mut() else {
        return;
    };
    for row in rows {
        if row["state"] == "running" {
            continue;
        }
        let Some(id) = row["id"].as_str().and_then(|id| Uuid::parse_str(id).ok()) else {
            continue;
        };
        if retained.contains(&id) {
            row["activityAvailable"] = true.into();
        }
    }
}

fn conversation_detail(tx: &Transaction<'_>, row: &Conversation) -> Api<(Value, Option<Uuid>)> {
    let mut value = summary(row);
    let page = tx.page(row.id, None).map_err(storage)?.ok_or(STORAGE)?;
    let latest = page.turns.last().map(|turn| turn.id);
    value["turns"] = serde_json::to_value(page.turns).map_err(|_| STORAGE)?;
    value["before"] = json!(page.before);
    Ok((value, latest))
}

async fn detail(
    app: &Core,
    read: impl FnOnce(&Document, &Transaction<'_>) -> Api<(Value, Option<Uuid>)> + Send + 'static,
) -> Api<Json<Value>> {
    let (mut value, latest) = app
        .journal_with(move |doc, tx| Ok((read(doc, tx)?, false)))
        .await?;
    let sink = latest.and_then(|turn| app.progress(turn));
    let goal_config = value["agent"]
        .as_str()
        .and_then(|agent| app.config.goal_status(agent));
    let mut goal = sink
        .as_ref()
        .and_then(|sink| sink.goal.as_ref())
        .and_then(crate::goal_status::Status::latest);
    let mut goal_absent = false;
    value["progress"] = if let Some(sink) = &sink {
        sink.snapshot().await
    } else {
        Value::Null
    };
    let conversation = value["id"].as_str().and_then(|id| Uuid::parse_str(id).ok());
    let retained = if let Some(conversation) = conversation {
        let turns = app.turns.lock().unwrap();
        if let Some(latest) = latest
            && let Some(entry) = turns
                .recent_activity
                .iter()
                .find(|entry| entry.conversation == conversation && entry.turn == latest)
        {
            if goal.is_none() {
                goal = entry.goal.clone();
            }
            goal_absent = entry.goal_absent;
            if value["progress"].is_null() && entry.log.has_details() {
                value["recentActivity"] = entry.log.view();
            }
            if let Some(failure) = entry.home_failure {
                value["homeLinkGuidance"] = failure.guidance().into();
                if matches!(failure, crate::home_link::LinkFailure::History)
                    && value["executionContext"]["homeLink"] == "linked"
                {
                    value["executionContext"]["nativeHistoryUnavailable"] = true.into();
                }
            }
        }
        turns.activity_turn_ids(conversation)
    } else {
        vec![]
    };
    mark_recent_activity(&mut value, &retained);
    value["activityTurnIds"] = json!(retained);
    if let Some(config) = goal_config {
        value["goalStatusEnabled"] = true.into();
        if config.local_recovery_status {
            value["goalRecoveryEnabled"] = true.into();
        }
        let origin = config.workboard_origin();
        if let Some(goal) = goal {
            value["goalStatus"] = goal.browser_view(origin.as_ref());
        } else if goal_absent {
            value["goalStatusAbsent"] = true.into();
        } else if let Some(origin) = origin {
            value["goalWorkboardOrigin"] = Value::String(origin.into());
        }
    }
    Ok(Json(value))
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Approval {
    id: Uuid,
    title: String,
    preview: String,
    can_approve: bool,
}

struct PendingApproval {
    view: Approval,
    allow_once: String,
    reject_once: Option<String>,
    expires: Instant,
    current: Arc<std::sync::atomic::AtomicBool>,
    reply: tokio::sync::oneshot::Sender<Value>,
}

impl PendingApproval {
    fn is_current(&self, now: Instant) -> bool {
        self.expires > now && self.current.load(Ordering::Acquire) && !self.reply.is_closed()
    }
}

#[derive(Default)]
struct Approvals {
    closed: bool,
    pending: BTreeMap<Uuid, PendingApproval>,
}

#[derive(Clone, Default)]
struct Progress {
    text: String,
    cancellation: Option<&'static str>,
    activity: ActivityLog,
    typing_until: Option<Instant>,
}

struct TurnSink {
    progress: Mutex<Progress>,
    cancel: watch::Sender<bool>,
    approvals: Mutex<Approvals>,
    goal: Option<crate::goal_status::Status>,
    recovery_opted_in: bool,
}

#[derive(Clone)]
struct TerminalResult {
    state: TurnState,
    reply: String,
    reply_truncated: bool,
}

struct CachedActivity {
    conversation: Uuid,
    turn: Uuid,
    log: ActivityLog,
    home_failure: Option<crate::home_link::LinkFailure>,
    goal: Option<crate::goal_status::Projection>,
    recovery: Option<recovery::Binding>,
    goal_absent: bool,
}

#[derive(Default)]
struct Workers {
    active: BTreeMap<Uuid, Arc<TurnSink>>,
    pending: BTreeMap<Uuid, TerminalResult>,
    recent_activity: VecDeque<CachedActivity>,
}

impl Workers {
    fn remember_activity(&mut self, entry: CachedActivity) {
        if self.recent_activity.len() >= MAX_RECENT_ACTIVITY {
            self.recent_activity.pop_front();
        }
        self.recent_activity.push_back(entry);
    }

    fn activity_turn_ids(&self, conversation: Uuid) -> Vec<Uuid> {
        self.recent_activity
            .iter()
            .filter(|entry| entry.conversation == conversation && entry.log.has_details())
            .map(|entry| entry.turn)
            .collect()
    }
}

// Only the spawned turn task owns this registration. Dropping that task,
// including at shutdown, cannot discard an already collected result.
struct Worker<'a> {
    core: &'a Core,
    id: Uuid,
}

impl Drop for Worker<'_> {
    fn drop(&mut self) {
        self.core.turns.lock().unwrap().active.remove(&self.id);
    }
}

fn bounded_label(value: &str, maximum: usize) -> Option<String> {
    if value.is_empty() || value.chars().any(char::is_control) {
        return None;
    }
    let mut output = String::new();
    for character in value.chars() {
        if output.len().saturating_add(character.len_utf8()) > maximum {
            break;
        }
        output.push(character);
    }
    (!output.is_empty()).then_some(output)
}

impl TurnSink {
    async fn pending_approval_count(&self) -> usize {
        let approvals = self.approvals.lock().await;
        if approvals.closed || *self.cancel.borrow() {
            return 0;
        }
        let now = Instant::now();
        approvals
            .pending
            .values()
            .filter(|request| request.is_current(now))
            .count()
    }

    async fn snapshot(&self) -> Value {
        let progress = self.progress.lock().await.clone();
        let typing = progress
            .typing_until
            .is_some_and(|until| Instant::now() < until);
        let mut approvals = self.approvals.lock().await;
        let now = Instant::now();
        let expired = approvals
            .pending
            .iter()
            .filter_map(|(id, pending)| (now >= pending.expires).then_some(*id))
            .collect::<Vec<_>>();
        for id in expired {
            if let Some(pending) = approvals.pending.remove(&id) {
                pending
                    .current
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                let _ = pending
                    .reply
                    .send(crate::connectors::matrix_permissions::cancelled());
            }
        }
        let rows = approvals
            .pending
            .values()
            .filter(|pending| pending.is_current(now))
            .map(|pending| pending.view.clone())
            .collect::<Vec<_>>();
        let mut view = progress.activity.view();
        view["text"] = progress.text.into();
        view["cancellation"] = json!(progress.cancellation);
        view["status"] = (if typing { "typing" } else { "working" }).into();
        view["typing"] = typing.into();
        view["approvals"] = json!(rows);
        view
    }

    async fn request_approval(&self, request: crate::acp::PermissionRequest, cwd: PathBuf) {
        let cancelled = crate::connectors::matrix_permissions::cancelled;
        let Some((preview, allow_once, reject_once)) =
            crate::connectors::matrix_permissions::native_preview(&request.params, &cwd)
        else {
            let _ = request.reply.send(cancelled());
            return;
        };
        if !request.current.load(std::sync::atomic::Ordering::SeqCst) {
            let _ = request.reply.send(cancelled());
            return;
        }
        let title = request.params["toolCall"]["title"]
            .as_str()
            .or_else(|| request.params["toolCall"]["name"].as_str())
            .and_then(|value| bounded_label(value, 240))
            .unwrap_or_else(|| "Tool operation".into());
        let mut approvals = self.approvals.lock().await;
        if approvals.closed || approvals.pending.len() >= MAX_APPROVALS {
            drop(approvals);
            let _ = request.reply.send(cancelled());
            return;
        }
        let id = Uuid::new_v4();
        approvals.pending.insert(
            id,
            PendingApproval {
                view: Approval {
                    id,
                    title,
                    preview,
                    can_approve: true,
                },
                allow_once,
                reject_once,
                expires: Instant::now() + APPROVAL_LIFETIME,
                current: request.current,
                reply: request.reply,
            },
        );
    }

    async fn decide_approval(&self, id: Uuid, approve: bool) -> bool {
        let pending = {
            let mut approvals = self.approvals.lock().await;
            if approvals.closed {
                return false;
            }
            approvals.pending.remove(&id)
        };
        let Some(pending) = pending else {
            return false;
        };
        if Instant::now() >= pending.expires
            || !pending.current.load(std::sync::atomic::Ordering::SeqCst)
        {
            pending
                .current
                .store(false, std::sync::atomic::Ordering::SeqCst);
            let _ = pending
                .reply
                .send(crate::connectors::matrix_permissions::cancelled());
            return false;
        }
        let outcome = if approve {
            json!({"outcome":"selected", "optionId":pending.allow_once})
        } else if let Some(reject_once) = pending.reject_once {
            json!({"outcome":"selected", "optionId":reject_once})
        } else {
            crate::connectors::matrix_permissions::cancelled()
        };
        pending.reply.send(outcome).is_ok()
    }

    async fn cancel_approvals(&self) {
        let mut approvals = self.approvals.lock().await;
        approvals.closed = true;
        for (_, pending) in std::mem::take(&mut approvals.pending) {
            pending
                .current
                .store(false, std::sync::atomic::Ordering::SeqCst);
            let _ = pending
                .reply
                .send(crate::connectors::matrix_permissions::cancelled());
        }
    }
}

#[async_trait::async_trait]
impl Sink for TurnSink {
    async fn emit(&self, event: Value) -> Result<()> {
        if event["type"] == "chunk"
            && let Some(text) = event["text"].as_str()
        {
            let mut progress = self.progress.lock().await;
            append_limited(&mut progress.text, text, MAX_REPLY);
            progress.typing_until = Some(Instant::now() + TYPING_WINDOW);
        }
        if event["type"] == "workspace_cancel_status" {
            self.progress.lock().await.cancellation = Some(if event["sent"] == true {
                "sent"
            } else {
                "unconfirmed"
            });
        }
        if matches!(
            event["type"].as_str(),
            Some(
                "activity"
                    | "tool_output"
                    | "tool_result"
                    | "team_activity"
                    | "team_activity_limit"
            )
        ) {
            let mut progress = self.progress.lock().await;
            if progress.activity.record(&event) {
                progress.typing_until = None;
            }
        }
        if event["type"] == "error"
            && event["message"] == "Activity stream overflow; final response remains intact."
        {
            self.progress.lock().await.activity.mark_incomplete();
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl WorkspaceToolApprovals for TurnSink {
    async fn request(&self, request: crate::acp::PermissionRequest, cwd: PathBuf) {
        self.request_approval(request, cwd).await;
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewTurn {
    revision: u64,
    text: String,
    #[serde(default)]
    images: Value,
}

enum SendError {
    Route(Error),
    Cooldown(u64),
}

impl From<Error> for SendError {
    fn from(error: Error) -> Self {
        Self::Route(error)
    }
}

impl IntoResponse for SendError {
    fn into_response(self) -> Response {
        match self {
            Self::Route(error) => error.into_response(),
            Self::Cooldown(seconds) => (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, seconds.to_string())],
                Json(json!({"code": "workspace_cooldown"})),
            )
                .into_response(),
        }
    }
}

fn remaining_send_cooldown(last: Option<Instant>, config: &Value) -> Option<u64> {
    // Preserve the existing limit's default and bound its effective window.
    let seconds = config["rateLimitSeconds"]
        .as_f64()
        .unwrap_or(crate::config::DEFAULT_MESSAGE_COOLDOWN_SECONDS as f64)
        .clamp(0.0, crate::config::MAX_MESSAGE_COOLDOWN_SECONDS as f64);
    last.and_then(|last| {
        let remaining = seconds - last.elapsed().as_secs_f64();
        (remaining > 0.0).then(|| remaining.ceil() as u64)
    })
}

async fn send(
    State(app): State<App>,
    Path(agent): Path<String>,
    Json(input): Json<NewTurn>,
) -> Result<(StatusCode, Json<Turn>), SendError> {
    let bridge = app.agents.get(&agent).ok_or(NOT_FOUND)?.clone();
    if app.model_replacement_pending(&agent){return Err(MODEL_PROFILE_PENDING.into());}
    if workspace_control_prompt(&input.text) {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "Workspace control commands must be handled in the Workspace UI. Use its command menu.",
        )
            .into());
    }
    let cooldown = app.cooldowns.get(&agent).ok_or(NOT_FOUND)?.clone();
    // Give a known, definitely-unsent rejection priority over worker capacity.
    // Recheck inside the owned worker before taking any journal action.
    if let Some(seconds) = remaining_send_cooldown(*cooldown.lock().await, &bridge.config) {
        return Err(SendError::Cooldown(seconds));
    }
    let mut workers = app.workers.lock().await;
    while let Some(result) = workers.try_join_next() {
        if result.is_err() {
            eprintln!("Private workspace turn task failed");
        }
    }
    if *app.stop.borrow() || app.stop.has_changed().is_err() || workers.len() >= MAX_ACTIVE {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            "Workspace is stopping or busy",
        )
            .into());
    }
    let core = app.core.clone();
    let (ack, receipt) = tokio::sync::oneshot::channel();
    // The owned worker, not a cancellable HTTP future, handles admission and dispatch.
    workers.spawn(async move {
        let mut last = cooldown.lock().await;
        if core.model_replacement_pending(&agent){let _=ack.send(Err(MODEL_PROFILE_PENDING.into()));return;}
        if let Some(seconds) = remaining_send_cooldown(*last, &bridge.config) {
            let _ = ack.send(Err(SendError::Cooldown(seconds)));
            return;
        }
        let turn_id = Uuid::new_v4();
        let (cancel, receiver) = watch::channel(false);
        let sink = Arc::new(TurnSink {
            progress: Mutex::default(),
            cancel,
            approvals: Mutex::default(),
            goal: core.config.goal_status(&agent).map(|_| Default::default()),
            recovery_opted_in: core
                .config
                .goal_status(&agent)
                .is_some_and(|config| config.local_recovery_status),
        });
        let worker = core.register(turn_id, sink.clone());
        let check_backend = bridge.clone();
        let budget_bridge = bridge.clone();
        let owner = core.config.owner.clone();
        match reserve(
            &core,
            agent,
            bridge.config["web"]["attachments"].clone(),
            move |id, selection, backend| {
                workspace_image_budget(&budget_bridge, id, selection, backend)
            },
            turn_id,
            input,
            move |conversation, selection, approved_backend| {
                if crate::backend::harness_generated::Generated::replacement_blocks(&check_backend.config["acp"]["backends"]["soulsteads"],conversation).unwrap_or(true){return Err(MODEL_PROFILE_NEW_CHAT);}
                if approved_backend.is_some_and(|backend| {
                    !check_backend.workspace_backend_choice_available(backend)
                        || !check_backend
                            .workspace_execution(conversation, selection, Some(backend))
                            .is_ok_and(|execution| {
                                !matches!(
                                    execution.binding,
                                    crate::runtime::WorkspaceBinding::Unverified
                                )
                            })
                }) {
                    return Err(BACKEND_CHOICE_REVOKED);
                }
                let backend = check_backend
                    .workspace_admit_backend(&owner, conversation, selection, approved_backend)
                    .map_err(|error| {
                        match error.downcast_ref::<crate::home_link::LinkFailure>() {
                            Some(failure) => (StatusCode::FAILED_DEPENDENCY, failure.guidance()),
                            None => storage(error),
                        }
                    })?;
                if check_backend.absolute_backend_is_unavailable(&backend) {
                    return Err(BACKEND_UNAVAILABLE);
                }
                Ok(())
            },
        )
        .await
        {
            Ok((turn, images, selection, backend)) => {
                *last = Some(Instant::now());
                drop(last);
                let _ = ack.send(Ok((StatusCode::ACCEPTED, Json(turn.clone()))));
                run_turn(
                    worker, turn, bridge, images, selection, backend, &sink, receiver,
                )
                .await;
            }
            Err(error) => {
                let _ = ack.send(Err(error.into()));
            }
        }
    });
    drop(workers);
    receipt.await.map_err(|_| STORAGE)?
}

async fn reserve(
    core: &Core,
    agent: String,
    limits: Value,
    image_budget_for: impl FnOnce(Option<Uuid>, Option<&WorkspaceHomeLink>, Option<&str>) -> ImageBudget
    + Send
    + 'static,
    turn_id: Uuid,
    input: NewTurn,
    check_backend: impl FnOnce(Option<Uuid>, Option<&WorkspaceHomeLink>, Option<&str>) -> Api<()>
    + Send
    + 'static,
) -> Api<(Turn, Vec<Value>, Option<WorkspaceHomeLink>, Option<String>)> {
    let config = core.config.clone();
    core.journal_with(move |doc, tx| {
        let existing = direct_chat(doc, &agent);
        let id = existing.map(|row| row.id);
        let selection = existing.and_then(|row| row.home_link.clone());
        let backend = existing.and_then(|row| row.backend.clone());
        if backend.as_deref().is_some_and(|backend| !config.approves_backend(&agent, backend)) {
            return Err(BACKEND_CHOICE_REVOKED);
        }
        let running = tx.running().map_err(storage)?;
        if existing.map_or(0, |row| row.revision) != input.revision
            || running.iter().any(|turn| Some(turn.conversation) == id)
        {
            return Err(CONFLICT);
        }
        if running.len() >= MAX_ACTIVE {
            return Err((StatusCode::SERVICE_UNAVAILABLE, "Workspace is busy"));
        }
        let images = crate::web::validate_images(&input.images, &limits).map_err(|_| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                "Image attachments do not meet this agent's configured limits",
            )
        })?;
        if images.iter().any(|img| {
            !matches!(
                img["mimeType"].as_str(),
                Some("image/jpeg" | "image/png" | "image/webp")
            ) || img["data"]
                .as_str()
                .is_none_or(|data| data.len() > MAX_IMAGE_FILE_BYTES.div_ceil(3) * 4)
        }) {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "Attachment exceeds the workspace format or size limit",
            ));
        }
        if !images.is_empty() {
            let budget = image_budget_for(id, selection.as_ref(), backend.as_deref());
            let mut total = 0;
            for img in &images {
                // Already validated Base64: compute raw bytes without decoding again.
                let data = img["data"].as_str().ok_or(STORAGE)?;
                let bytes = data.len() / 4 * 3 - (data.len() - data.trim_end_matches('=').len());
                if bytes > budget.max_file {
                    return Err((StatusCode::UNPROCESSABLE_ENTITY,
                        "An image exceeds this agent's per-image attachment budget; choose a smaller image"));
                }
                total += bytes;
            }
            if total > budget.max_total {
                return Err((StatusCode::UNPROCESSABLE_ENTITY,
                    "Images exceed this agent's combined attachment budget; choose smaller or fewer images"));
            }
        }
        let text = input.text.trim().to_owned();
        if !valid_prompt(&text, images.len()) {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "Enter a message or attach an allowed image",
            ));
        }
        // Fail before any durable admission or revision change. Other failures
        // after admission retain their existing uncertain-delivery handling.
        check_backend(id, selection.as_ref(), backend.as_deref())?;
        let revision = input.revision.checked_add(1).ok_or(STORAGE)?;
        let id = if let Some(id) = id {
            doc.conversations
                .iter_mut()
                .find(|row| row.id == id)
                .ok_or(STORAGE)?
                .revision = revision;
            id
        } else {
            if doc.conversations.len() >= MAX_SESSIONS {
                return Err((StatusCode::CONFLICT, "Workspace conversation limit reached"));
            }
            let id = Uuid::new_v4();
            doc.conversations.push(Conversation {
                id,
                title: agent.clone(),
                agent,
                archived: false,
                revision,
                creation: None,
                home_link: None,
                backend: None,
            });
            id
        };
        let turn = Turn {
            id: turn_id,
            conversation: id,
            state: TurnState::Running,
            text,
            attachments: images.len(),
            reply: String::new(),
            reply_truncated: false,
        };
        tx.insert(&turn).map_err(storage)?;
        Ok(((turn, images, selection, backend), true))
    })
    .await
}

async fn run_turn(
    worker: Worker<'_>,
    turn: Turn,
    bridge: Arc<Bridge>,
    images: Vec<Value>,
    selection: Option<WorkspaceHomeLink>,
    backend: Option<String>,
    sink: &TurnSink,
    cancel: watch::Receiver<bool>,
) {
    let turns = worker.core.turns.clone();
    let id = worker.id;
    let generated=&bridge.config["acp"]["backends"]["soulsteads"];
    let model_identity=if generated.get(crate::backend::harness_generated::FIELD).is_some(){
        bridge.workspace_admit_backend(&worker.core.config.owner,Some(turn.conversation),selection.as_ref(),backend.as_deref()).ok()
            .filter(|backend|backend=="soulsteads")
            .and_then(|_|crate::backend::harness_generated::Generated::binding_key(generated).ok().flatten())
    }else{None};
    let collected = Arc::new(move |text: &str, stop: Option<&str>| {
        let mut reply = String::new();
        let reply_truncated = append_limited(&mut reply, text, MAX_REPLY);
        // A capped transcript prefix can be blank even if the collected reply contains text.
        let has_reply = text
            .chars()
            .any(|c| valid_transcript_char(c) && !c.is_whitespace() && c != '\u{feff}');
        let state = match stop {
            Some("end_turn") if has_reply => TurnState::Completed,
            Some("cancelled") => TurnState::Cancelled,
            _ => TurnState::Stopped,
        };
        let mut turns = turns.lock().unwrap();
        // Only the owning worker can publish a terminal result.
        if turns.active.contains_key(&id) {
            turns.pending.entry(id).or_insert(TerminalResult {
                state,
                reply,
                reply_truncated,
            });
        }
    });
    let approval_sink = worker
        .core
        .config
        .tool_approvals
        .then_some(sink as &dyn WorkspaceToolApprovals);
    let home = selection.map(|selection| {
        let expected = selection.clone();
        let conversation = turn.conversation;
        let core = worker.core;
        WorkspaceHomeTurn {
            selection,
            publish: Box::new(move |binding| {
                Box::pin(async move {
                    core.publish_home_binding(conversation, id, expected, binding)
                        .await
                        .map_err(|_| crate::home_link::LinkFailure::BindingPublication.into())
                })
            }),
        }
    });
    let result = bridge
        .workspace_prompt(
            &worker.core.config.owner,
            turn.conversation,
            turn.id,
            &turn.text,
            images,
            home,
            backend.as_deref(),
            sink.goal.clone(),
            sink.recovery_opted_in,
            (sink, cancel, collected, approval_sink),
        )
        .await;
    sink.cancel_approvals().await;
    let activity = sink.progress.lock().await.activity.clone();
    let goal = sink
        .goal
        .as_ref()
        .and_then(crate::goal_status::Status::latest)
        .map(crate::goal_status::Projection::after_turn);
    let goal_absent = sink.goal.is_some() && goal.is_none() && result.is_ok();
    let recovery = sink
        .goal
        .as_ref()
        .and_then(crate::goal_status::Status::recovery);
    let home_failure = result
        .as_ref()
        .err()
        .and_then(|error| error.downcast_ref::<crate::home_link::LinkFailure>())
        .copied();
    if activity.has_details() || home_failure.is_some() || goal.is_some() || goal_absent {
        worker
            .core
            .turns
            .lock()
            .unwrap()
            .remember_activity(CachedActivity {
                conversation: turn.conversation,
                turn: turn.id,
                log: activity,
                home_failure,
                goal,
                recovery,
                goal_absent,
            });
    }
    let model_result_ok=result.is_ok();
    if let Err(error) = result {
        worker.record(TerminalResult {
            state: if error.is::<crate::backend::PromptNotDispatched>() {
                TurnState::Cancelled
            } else {
                TurnState::Interrupted
            },
            reply: String::new(),
            reply_truncated: false,
        });
    }
    let core = worker.core;
    // Keep the durable turn running until this worker releases its transport
    // fence. Shutdown also releases it, but only after disabling admission.
    drop(worker);
    if let Some(identity)=model_identity{
        let confirmed=core.journal_with(move|_,tx|{
            let settled=tx.get(id).map_err(storage)?.is_some_and(|row|row.state==TurnState::Completed&&!row.reply.trim().is_empty());
            Ok((settled,false))
        }).await;
        if confirmed.is_err(){eprintln!("Could not confirm private workspace turn completion");}
        if let Ok(mut observed)=core.model_replies.lock(){
            if model_result_ok && confirmed==Ok(true){observed.insert(identity);}else{observed.remove(&identity);}
        }
    } else if core.journal(|_|Ok(((),false))).await.is_err(){
        eprintln!("Could not confirm private workspace turn completion");
    }
}

impl Worker<'_> {
    fn record(&self, result: TerminalResult) {
        self.core
            .turns
            .lock()
            .unwrap()
            .pending
            .entry(self.id)
            .or_insert(result);
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalInput {
    decision: ApprovalDecision,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ApprovalDecision {
    Approve,
    Deny,
}

async fn decide_approval(
    State(app): State<App>,
    Path((id, turn, approval)): Path<(Uuid, Uuid, Uuid)>,
    Json(input): Json<ApprovalInput>,
) -> Api<(StatusCode, Json<Value>)> {
    if !app.config.tool_approvals {
        return Err(CONFLICT);
    }
    let agents = app.agents.clone();
    app.journal_with(move |doc, tx| {
        if !doc
            .conversations
            .iter()
            .any(|row| row.id == id && agents.contains_key(&row.agent))
        {
            return Err(NOT_FOUND);
        }
        let row = tx
            .get(turn)
            .map_err(storage)?
            .filter(|row| row.conversation == id)
            .ok_or(NOT_FOUND)?;
        (row.state == TurnState::Running)
            .then_some(())
            .ok_or(CONFLICT)?;
        Ok(((), false))
    })
    .await?;
    let sink = app.progress(turn).ok_or(CONFLICT)?;
    let approve = matches!(input.decision, ApprovalDecision::Approve);
    if !sink.decide_approval(approval, approve).await {
        return Err(CONFLICT);
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"approval":approval, "decision":if approve {"approve"} else {"deny"}})),
    ))
}

async fn cancel(
    State(app): State<App>,
    Path((id, turn)): Path<(Uuid, Uuid)>,
) -> Api<(StatusCode, Json<Value>)> {
    let agents = app.agents.clone();
    app.journal_with(move |doc, tx| {
        if !doc
            .conversations
            .iter()
            .any(|row| row.id == id && agents.contains_key(&row.agent))
        {
            return Err(NOT_FOUND);
        }
        let row = tx
            .get(turn)
            .map_err(storage)?
            .filter(|row| row.conversation == id)
            .ok_or(NOT_FOUND)?;
        if row.state != TurnState::Running {
            return Err(CONFLICT);
        }
        Ok(((), false))
    })
    .await?;
    let sink = app.progress(turn).ok_or(CONFLICT)?;
    // Closing this lock first makes Stop and a decision a single ordered race:
    // a decision already accepted may finish; later decisions are rejected.
    sink.cancel_approvals().await;
    let mut progress = sink.progress.lock().await;
    if progress.cancellation.is_none() {
        sink.cancel.send(true).map_err(|_| CONFLICT)?;
        progress.cancellation = Some("requested");
    }
    let cancellation = progress.cancellation;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"cancellation":cancellation})),
    ))
}

#[cfg(test)]
#[path = "server/durability_tests.rs"]
mod durability_tests;

#[cfg(test)]
mod credential_setup_tests;
