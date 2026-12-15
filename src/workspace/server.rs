use super::{
    Config,
    login::{AttemptError, Login},
};
use crate::{
    private_journal::Disk,
    runtime::{Bridge, Sink, WorkspaceToolApprovals},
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
const MAX_IMAGE_FILE_BYTES: usize = 5 * 1024 * 1024;
const MAX_IMAGES: usize = 4;
// Keep room for escaped prompt text (at most twice MAX_PROMPT), session ID,
// fields, and framing. The ACP sender still enforces the serialized frame cap.
const IMAGE_WIRE_HEADROOM: usize = 128 * 1024;
const MAX_REPLY: usize = 64 * 1024;
const MAX_ACTIVE: usize = 4;
const MAX_RECENT_ACTIVITY: usize = 8;
const MAX_TOOL_OUTPUT: usize = 8 * 1024;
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
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Creation {
    request: Uuid,
    title: String,
}

fn summary(row: &Conversation) -> Value {
    json!({"id": row.id, "agent": row.agent, "title": row.title,
           "archived": row.archived, "revision": row.revision})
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
        for row in &self.conversations {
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
    login: Option<Login>,
    agents: Arc<BTreeMap<String, Arc<Bridge>>>,
    disk: Arc<Mutex<Store>>,
    turns: Arc<RegistryLock<Workers>>,
    stopping: AtomicBool,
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
            let listener = UnixListener::bind(&path).context("Cannot bind private workspace socket; check the configured directory and existing listener")?;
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
        Ok(Self {
            core: Arc::new(Core {
                config: Arc::new(config),
                login,
                agents: Arc::new(agents),
                disk: Arc::new(Mutex::new(disk)),
                turns: Arc::default(),
                stopping: AtomicBool::new(false),
                #[cfg(test)]
                write_fault: Arc::default(),
            }),
            listener,
            socket,
        })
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
            .route("/login.css", get(login_styles))
            .route("/logout", post(sign_out))
            .route("/workspace.js", get(script))
            .route("/workspace.css", get(styles))
            .route("/favicon.svg", get(crate::web::favicon))
            .route("/api/workspace", get(workspace))
            .route("/api/settings", get(settings).patch(save_settings))
            .route("/api/agents/{agent}/chat", get(chat))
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
            .route("/api/conversations/{id}/turns/{turn}/activity", get(past_activity))
            .route("/api/conversations/{id}/turns/{turn}/cancel", post(cancel))
            .route(
                "/api/conversations/{id}/turns/{turn}/approvals/{approval}",
                post(decide_approval),
            )
            .fallback(|| async { StatusCode::NOT_FOUND })
            .layer(DefaultBodyLimit::max(16 * 1024))
            .layer(middleware::from_fn_with_state(app.clone(), admit))
            .with_state(app.clone());
        let shutdown = wait_for_stop(stop.clone());
        let server = async move {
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
        tokio::pin!(server);
        let served = tokio::select! {
            result = &mut server => Some(result),
            () = wait_for_stop(stop) => None,
        };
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
    let origin_allowed =
        safe_method || exact_header(request.headers(), "origin", &app.config.origin);
    // Only the direct listener checks Host. The Unix socket remains behind a
    // trusted proxy and does not derive identity from any forwarded header here.
    let host_allowed = app
        .config
        .origin
        .strip_prefix("http://")
        .is_none_or(|host| {
            exact_header(request.headers(), "host", host) && request.uri().authority().is_none()
        });
    let path = request.uri().path();
    let browser_document = matches!(path, "/" | "/login");
    let mut response = if *app.stop.borrow() || app.stop.has_changed().is_err() {
        (StatusCode::SERVICE_UNAVAILABLE, "Workspace is stopping").into_response()
    } else if !host_allowed {
        (StatusCode::FORBIDDEN, "Workspace host denied").into_response()
    } else if let Some(login) = &app.login {
        let public = matches!(path, "/login" | "/login.css" | "/logout");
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
            .replace("<!-- workspace-sign-out -->", sign_out),
    )
}

fn login_view(status: StatusCode, message: &'static str) -> Response {
    (
        status,
        Html(
            include_str!("../../assets/workspace-login.html")
                .replace("<!-- login-feedback -->", message),
        ),
    )
        .into_response()
}

async fn login_page(State(app): State<App>, headers: HeaderMap) -> Response {
    match &app.login {
        None => StatusCode::NOT_FOUND.into_response(),
        Some(login) if login.admitted(&headers) => Redirect::to("/").into_response(),
        Some(_) => login_view(StatusCode::OK, ""),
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
    match login.attempt(&input.access_key, &headers) {
        Ok(cookie) => ([("set-cookie", cookie)], Redirect::to("/")).into_response(),
        Err(AttemptError::Invalid) => login_view(StatusCode::UNAUTHORIZED, INVALID_LOGIN),

        Err(AttemptError::Unavailable) => login_view(
            StatusCode::SERVICE_UNAVAILABLE,
            r#"<p role="alert">Sign-in is temporarily unavailable.</p>"#,
        ),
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
            "{}\n{}",
            include_str!("../../assets/web-message-renderer.js"),
            include_str!("../../assets/workspace.js"),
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

fn workspace_image_budget(bridge: &Bridge, id: Option<Uuid>) -> ImageBudget {
    // A backend lookup error must not cause us to advertise the looser budget.
    image_budget(
        bridge
            .workspace_transport(id)
            .unwrap_or(crate::backend::Transport::Acp),
    )
}

fn image_options(bridge: &Bridge, id: Option<Uuid>) -> Value {
    let limits = &bridge.config["web"]["attachments"];
    if limits["enabled"] != true {
        return Value::Null;
    }
    let budget = workspace_image_budget(bridge, id);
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
        .map(|(id, bridge)| (id, json!({"images": image_options(bridge, None)})))
        .collect();
    Json(
        json!({"agents": app.agents.keys().collect::<Vec<_>>(), "agentOptions": agent_options, "scope":"private workspace"}),
    )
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

// Rows are in creation order. Legacy writes that could change this selection are
// no longer exposed. Keeping the chosen row's UUID preserves its ACP binding.
fn direct_chat<'a>(doc: &'a Document, agent: &str) -> Option<&'a Conversation> {
    doc.conversations
        .iter()
        .rev()
        .find(|row| row.agent == agent && !row.archived)
}

async fn chat(
    State(app): State<App>,
    Path(agent): Path<String>,
    headers: HeaderMap,
) -> Api<Response> {
    let bridge = app.agents.get(&agent).ok_or(NOT_FOUND)?.clone();
    let Json(mut row) = detail(&app, move |doc, tx| {
        if let Some(row) = direct_chat(doc, &agent) {
            conversation_detail(tx, row)
        } else {
            Ok((
                json!({"id": null, "agent": agent, "title": agent, "archived": false,
                "revision": 0, "turns": [], "before": null}),
                None,
            ))
        }
    })
    .await?;
    let id = row["id"].as_str().and_then(|id| Uuid::parse_str(id).ok());
    row["imageLimits"] = image_options(&bridge, id);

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
    let mut value = app.journal_with(move |doc, tx| {
        if !doc.conversations.iter().any(|row| row.id == id && agents.contains_key(&row.agent)) {
            return Err(NOT_FOUND);
        }
        let page = tx.page(id, Some(query.before)).map_err(storage)?.ok_or(NOT_FOUND)?;
        Ok((serde_json::to_value(page).map_err(|_| STORAGE)?, false))
    }).await?;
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
        if !doc.conversations.iter().any(|row| row.id == id && agents.contains_key(&row.agent))
            || !tx.get(turn).map_err(storage)?.is_some_and(|row| row.conversation == id && row.state != TurnState::Running)
        {
            return Err(NOT_FOUND);
        }
        Ok(((), false))
    }).await?;
    let turns = app.turns.lock().unwrap();
    let activity = turns.recent_activity.iter()
        .find(|entry| entry.conversation == id && entry.turn == turn)
        .ok_or(NOT_FOUND)?;
    Ok(Json(activity.log.view()))
}

fn mark_recent_activity(value: &mut Value, retained: &[Uuid]) {
    let Some(rows) = value["turns"].as_array_mut() else { return; };
    for row in rows {
        if row["state"] == "running" { continue; }
        let Some(id) = row["id"].as_str().and_then(|id| Uuid::parse_str(id).ok()) else { continue; };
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
    value["progress"] = if let Some(sink) = sink {
        sink.snapshot().await
    } else {
        Value::Null
    };
    let conversation = value["id"].as_str().and_then(|id| Uuid::parse_str(id).ok());
    let retained = if let Some(conversation) = conversation {
        let turns = app.turns.lock().unwrap();
        if value["progress"].is_null()
            && let Some(latest) = latest
            && let Some(entry) = turns.recent_activity.iter()
                .find(|entry| entry.conversation == conversation && entry.turn == latest)
        {
            value["recentActivity"] = entry.log.view();
        }
        turns.activity_turn_ids(conversation)
    } else {
        vec![]
    };
    mark_recent_activity(&mut value, &retained);
    value["activityTurnIds"] = json!(retained);
    Ok(Json(value))
}

#[derive(Clone, Serialize)]
struct ToolOutput {
    id: String,
    title: String,
    text: String,
    truncated: bool,
}

#[derive(Clone, Default)]
struct ActivityLog {
    notices: Vec<(String, Value)>,
    output: Vec<ToolOutput>,
    incomplete: bool,
}

impl ActivityLog {
    fn record(&mut self, event: &Value) -> bool {
        let Some(id) = event["activityId"].as_str() else {
            return false;
        };
        let limit = crate::tools::WORKSPACE_TOOL_LIMIT;
        match event["type"].as_str() {
            Some("activity") => {
                let p = &event["toolPresentation"];
                if !matches!(p["kind"].as_str(), Some("tool_call" | "tool_page")) {
                    return false;
                }
                if let Some((_, row)) = self.notices.iter_mut().find(|(key, _)| key == id) {
                    row.clone_from(p);
                } else if self.notices.len() < limit {
                    self.notices.push((id.into(), p.clone()));
                }
            }
            Some(kind @ ("tool_output" | "tool_result")) => {
                let Some(text) = event["text"].as_str() else {
                    return false;
                };
                let row = match self.output.iter().position(|row| row.id == id) {
                    Some(i) => &mut self.output[i],
                    None if self.output.len() < limit => {
                        self.output.push(ToolOutput {
                            id: id.into(),
                            title: event["tool"].as_str().unwrap_or("Tool").into(),
                            text: String::new(),
                            truncated: false,
                        });
                        self.output.last_mut().unwrap()
                    }
                    None => return false,
                };
                if kind == "tool_result" {
                    row.text.clear();
                    row.truncated = false;
                }
                if !row.truncated {
                    row.truncated = append_limited(&mut row.text, text, MAX_TOOL_OUTPUT);
                }
            }
            _ => return false,
        }
        true
    }

    fn view(&self) -> Value {
        let mut rows = Vec::new();
        let mut completed = None;
        let mut push = |p: &Value| {
            rows.push(json!({"id":p["id"], "title":p["tool"], "kind":p["operation"],
                "status":p["status"], "arguments":p["arguments"], "command":p["command"], "skill":p["skill"],
                "icon":p["icon"], "label":p["label"]}));
        };
        for (_, p) in &self.notices {
            match p["kind"].as_str() {
                Some("tool_call") => push(p),
                Some("tool_page") if p["mode"] == "status" => {
                    completed = p["completed"].as_u64();
                    if !p["active"].is_null() {
                        push(&p["active"]);
                    }
                }
                Some("tool_page") => {
                    for row in p["entries"].as_array().into_iter().flatten() {
                        push(row);
                    }
                }
                _ => {}
            }
        }
        json!({"activity":rows,"toolOutput":self.output,"completedTools":completed,"activityIncomplete":self.incomplete})
    }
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

#[derive(Default)]
struct Approvals {
    closed: bool,
    pending: BTreeMap<Uuid, PendingApproval>,
}

#[derive(Clone)]
struct Progress {
    text: String,
    cancellation: Option<&'static str>,
    activity: ActivityLog,
    typing_until: Option<Instant>,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            text: String::new(),
            cancellation: None,
            activity: ActivityLog::default(),
            typing_until: None,
        }
    }
}

struct TurnSink {
    progress: Mutex<Progress>,
    cancel: watch::Sender<bool>,
    approvals: Mutex<Approvals>,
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
}

#[derive(Default)]
struct Workers {
    active: BTreeMap<Uuid, Arc<TurnSink>>,
    pending: BTreeMap<Uuid, TerminalResult>,
    recent_activity: VecDeque<CachedActivity>,
}

impl Workers {
    fn activity_turn_ids(&self, conversation: Uuid) -> Vec<Uuid> {
        self.recent_activity.iter()
            .filter(|entry| entry.conversation == conversation)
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

fn append_bounded(output: &mut String, text: &str) -> bool {
    append_limited(output, text, MAX_REPLY)
}

fn append_limited(output: &mut String, text: &str, maximum: usize) -> bool {
    for c in text.chars().filter(|c| valid_transcript_char(*c)) {
        if output.len() + c.len_utf8() > maximum {
            return true;
        }
        output.push(c);
    }
    false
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
    async fn snapshot(&self) -> Value {
        let progress = self.progress.lock().await.clone();
        let typing = progress
            .typing_until
            .is_some_and(|until| Instant::now() < until);
        let mut approvals = self.approvals.lock().await;
        let expired = approvals
            .pending
            .iter()
            .filter_map(|(id, pending)| (Instant::now() >= pending.expires).then_some(*id))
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
            append_bounded(&mut progress.text, text);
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
            Some("activity" | "tool_output" | "tool_result")
        ) {
            let mut progress = self.progress.lock().await;
            if progress.activity.record(&event) {
                progress.typing_until = None;
            }
        }
        if event["type"] == "error"
            && event["message"] == "Activity stream overflow; final response remains intact."
        {
            self.progress.lock().await.activity.incomplete = true;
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

async fn send(
    State(app): State<App>,
    Path(agent): Path<String>,
    Json(input): Json<NewTurn>,
) -> Api<(StatusCode, Json<Turn>)> {
    let bridge = app.agents.get(&agent).ok_or(NOT_FOUND)?.clone();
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
        ));
    }
    let core = app.core.clone();
    let (ack, receipt) = tokio::sync::oneshot::channel();
    // The owned worker, not a cancellable HTTP future, handles admission and dispatch.
    workers.spawn(async move {
        let turn_id = Uuid::new_v4();
        let (cancel, receiver) = watch::channel(false);
        let sink = Arc::new(TurnSink {
            progress: Mutex::default(),
            cancel,
            approvals: Mutex::default(),
        });
        let worker = core.register(turn_id, sink.clone());
        let check_backend = bridge.clone();
        let budget_bridge = bridge.clone();
        match reserve(
            &core,
            agent,
            bridge.config["web"]["attachments"].clone(),
            move |id| workspace_image_budget(&budget_bridge, id),
            turn_id,
            input,
            move |conversation| {
                let backend = match conversation {
                    Some(id) => check_backend
                        .selected("workspace", &id.to_string())
                        .map_err(storage)?,
                    None => check_backend.default_backend().to_owned(),
                };
                if check_backend.absolute_backend_is_unavailable(&backend) {
                    return Err(BACKEND_UNAVAILABLE);
                }
                Ok(())
            },
        )
        .await
        {
            Ok((turn, images)) => {
                let _ = ack.send(Ok((StatusCode::ACCEPTED, Json(turn.clone()))));
                run_turn(worker, turn, bridge, images, &sink, receiver).await;
            }
            Err(error) => {
                let _ = ack.send(Err(error));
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
    image_budget_for: impl FnOnce(Option<Uuid>) -> ImageBudget + Send + 'static,
    turn_id: Uuid,
    input: NewTurn,
    check_backend: impl FnOnce(Option<Uuid>) -> Api<()> + Send + 'static,
) -> Api<(Turn, Vec<Value>)> {
    core.journal_with(move |doc, tx| {
        let existing = direct_chat(doc, &agent);
        let id = existing.map(|row| row.id);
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
            let budget = image_budget_for(id);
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
        check_backend(id)?;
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
        Ok(((turn, images), true))
    })
    .await
}

async fn run_turn(
    worker: Worker<'_>,
    turn: Turn,
    bridge: Arc<Bridge>,
    images: Vec<Value>,
    sink: &TurnSink,
    cancel: watch::Receiver<bool>,
) {
    let turns = worker.core.turns.clone();
    let id = worker.id;
    let collected = Arc::new(move |text: &str, stop: Option<&str>| {
        let state = match stop {
            Some("end_turn") => TurnState::Completed,
            Some("cancelled") => TurnState::Cancelled,
            _ => TurnState::Stopped,
        };
        let text = text.to_owned();
        let mut reply = String::new();
        let reply_truncated = append_bounded(&mut reply, &text);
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
    let result = bridge
        .workspace_prompt(
            &worker.core.config.owner,
            turn.conversation,
            turn.id,
            &turn.text,
            images,
            (sink, cancel, collected, approval_sink),
        )
        .await;
    sink.cancel_approvals().await;
    let activity = sink.progress.lock().await.activity.clone();
    if !activity.notices.is_empty() || !activity.output.is_empty() || activity.incomplete {
        let mut turns = worker.core.turns.lock().unwrap();
        if turns.recent_activity.len() >= MAX_RECENT_ACTIVITY {
            turns.recent_activity.pop_front();
        }
        turns.recent_activity.push_back(CachedActivity {
            conversation: turn.conversation,
            turn: turn.id,
            log: activity,
        });
    }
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
    if core.journal(|_| Ok(((), false))).await.is_err() {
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
mod durability_tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn fixture() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let config = Config {
            directory: dir.path().canonicalize().unwrap(),
            owner: "fixture-owner".into(),
            origin: "https://workspace.example.org".into(),
            agents: vec![],
            tool_approvals: false,
            browser_login: false,
        };
        let workspace = Workspace::bind(config, BTreeMap::new()).unwrap();
        (dir, workspace)
    }

    #[test]
    fn workspace_image_budget_reserves_frame_and_http_headroom() {
        use crate::backend::Transport;
        let acp = image_budget(Transport::Acp);
        let native = image_budget(Transport::OpenCodeNative);
        assert_eq!(acp.max_file, acp.max_total);
        assert_eq!(
            native.max_file,
            crate::native_client::IMAGE_BASE64_MAX_BYTES / 4 * 3
        );
        assert!(native.max_total > acp.max_total);
        for (budget, wire) in [
            (acp, crate::acp::STDIO_FRAME_MAX_BYTES),
            (native, MAX_TURN_BODY),
        ] {
            assert!(
                (budget.max_total + MAX_IMAGES * 2).div_ceil(3) * 4 + IMAGE_WIRE_HEADROOM <= wire
            );
        }
    }

    #[tokio::test]
    async fn shutdown_reports_a_replaced_socket_path_without_removing_it() {
        let (dir, workspace) = fixture();
        let path = dir.path().join("workspace.sock");
        fs::remove_file(&path).unwrap();
        fs::write(&path, "replacement").unwrap();
        let (_shutdown, stop) = watch::channel(true);
        let result = workspace.serve(stop).await;
        assert_eq!(fs::read_to_string(path).unwrap(), "replacement");
        assert!(
            result.is_err(),
            "reported clean shutdown despite a replaced socket path"
        );
    }

    #[tokio::test]
    async fn settings_retry_observes_only_committed_revision() {
        let (_dir, workspace) = fixture();
        let core = workspace.core;
        let app = App {
            core: core.clone(),
            workers: Arc::default(),
            stop: watch::channel(false).1,
        };
        let setting = |revision| {
            Json(Settings {
                revision,
                default_agent: None,
                show_live_progress: false,
            })
        };
        core.write_fault.store(1, Ordering::SeqCst);
        assert_eq!(
            save_settings(State(app.clone()), setting(1)).await.err(),
            Some(STORAGE)
        );
        assert_eq!(settings(State(app.clone())).await.unwrap().0.revision, 1);
        core.write_fault.store(2, Ordering::SeqCst);
        assert_eq!(
            save_settings(State(app.clone()), setting(1)).await.err(),
            Some(STORAGE)
        );
        assert_eq!(
            save_settings(State(app.clone()), setting(1)).await.err(),
            Some(CONFLICT)
        );
        let Json(saved) = save_settings(State(app), setting(2)).await.unwrap();
        assert_eq!(saved.revision, 2);
        assert!(!saved.show_live_progress);
    }

    #[tokio::test]
    async fn settings_admitted_before_stop_cannot_write_after_final_settlement() {
        let (dir, workspace) = fixture();
        let core = workspace.core.clone();
        let before = fs::read(dir.path().join(JOURNAL)).unwrap();
        let (shutdown, stop) = watch::channel(false);
        let admitted = App {
            core: core.clone(),
            workers: Arc::default(),
            stop: stop.clone(),
        };
        let settings = Json(Settings {
            revision: 1,
            default_agent: None,
            show_live_progress: false,
        });
        // Model a handler that already crossed HTTP admission, but whose
        // decoded body only reaches the transaction after shutdown settles.
        let server = tokio::spawn(workspace.serve(stop));
        shutdown.send(true).unwrap();
        server.await.unwrap().unwrap();
        let result = save_settings(State(admitted), settings).await;
        assert_eq!(
            fs::read(dir.path().join(JOURNAL)).unwrap(),
            before,
            "a settings transaction wrote after shutdown settlement"
        );
        assert_eq!(
            result.err().map(|(status, _)| status),
            Some(StatusCode::SERVICE_UNAVAILABLE)
        );
    }

    #[tokio::test]
    async fn terminal_result_survives_a_transient_journal_write_failure() {
        let (_dir, workspace) = fixture();
        let core = workspace.core;
        let conversation = Uuid::new_v4();
        let turn = Uuid::new_v4();
        let sink = Arc::new(TurnSink {
            progress: Mutex::default(),
            cancel: watch::channel(false).0,
            approvals: Mutex::default(),
        });
        let worker = core.register(turn, sink);
        core.journal_with(move |doc, tx| {
            doc.conversations.push(Conversation {
                id: conversation,
                agent: "fixture".into(),
                title: "Notes".into(),
                archived: false,
                revision: 2,
                creation: None,
            });
            tx.insert(&Turn {
                id: turn,
                conversation,
                state: TurnState::Running,
                text: "Fixture".into(),
                attachments: 0,
                reply: String::new(),
                reply_truncated: false,
            })
            .unwrap();
            Ok(((), true))
        })
        .await
        .unwrap();
        worker.record(TerminalResult {
            state: TurnState::Completed,
            reply: "Actual reply".into(),
            reply_truncated: false,
        });
        drop(worker);
        core.write_fault.store(1, Ordering::SeqCst);
        assert_eq!(core.journal(|_| Ok(((), false))).await, Err(STORAGE));
        let settled = core
            .journal_with(move |_, tx| Ok((tx.get(turn).unwrap().unwrap(), false)))
            .await
            .unwrap();
        assert!(
            settled.state == TurnState::Completed,
            "known backend completion was lost after a journal fault"
        );
        assert_eq!(settled.reply, "Actual reply");
    }

    #[tokio::test]
    async fn admission_with_lost_commit_ack_does_not_duplicate_turn_or_conversation() {
        let (_dir, workspace) = fixture();
        let core = workspace.core;
        let input = || NewTurn {
            revision: 0,
            text: "Notes".into(),
            images: Value::Null,
        };
        let first = Uuid::new_v4();
        let attempt = |turn| {
            reserve(
                &core,
                "fixture".into(),
                Value::Null,
                |_| image_budget(crate::backend::Transport::Acp),
                turn,
                input(),
                |_| Ok(()),
            )
        };
        core.write_fault.store(2, Ordering::SeqCst);
        assert_eq!(attempt(first).await.err(), Some(STORAGE));
        assert_eq!(attempt(Uuid::new_v4()).await.err(), Some(CONFLICT));
        core.journal_with(move |doc, tx| {
            assert_eq!(doc.conversations.len(), 1);
            let page = tx.page(doc.conversations[0].id, None).unwrap().unwrap();
            assert_eq!(page.turns.len(), 1);
            assert_eq!(page.turns[0].id, first);
            assert!(page.turns[0].state == TurnState::Interrupted);
            Ok(((), false))
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn journal_recovers_abandoned_turns_after_write_failures() {
        for fault in [1, 2] {
            let dir = tempfile::Builder::new()
                .permissions(fs::Permissions::from_mode(0o700))
                .tempdir()
                .unwrap();
            let config = Config {
                directory: dir.path().canonicalize().unwrap(),
                owner: "fixture-owner".into(),
                origin: "https://workspace.example.org".into(),
                agents: vec![],
                tool_approvals: false,
                browser_login: false,
            };
            let workspace = Workspace::bind(config, BTreeMap::new()).unwrap();
            let core = workspace.core;
            let conversation = Uuid::new_v4();
            let turn = Uuid::new_v4();
            let (cancel, _receive) = watch::channel(false);
            let sink = Arc::new(TurnSink {
                progress: Mutex::default(),
                cancel,
                approvals: Mutex::default(),
            });
            let worker = core.register(turn, sink);
            if fault == 2 {
                core.write_fault.store(fault, Ordering::SeqCst);
            }
            let admitted = core
                .journal_with(move |doc, tx| {
                    doc.conversations.push(Conversation {
                        id: conversation,
                        agent: "fixture".into(),
                        title: "Notes".into(),
                        archived: false,
                        revision: 2,
                        creation: None,
                    });
                    tx.insert(&Turn {
                        id: turn,
                        conversation,
                        state: TurnState::Running,
                        text: "Fixture".into(),
                        attachments: 0,
                        reply: String::new(),
                        reply_truncated: false,
                    })
                    .unwrap();
                    Ok(((), true))
                })
                .await;
            if fault == 1 {
                admitted.unwrap();
                core.write_fault.store(fault, Ordering::SeqCst);
                assert!(
                    core.journal_with(move |_, tx| {
                        let mut row = tx.get(turn).unwrap().unwrap();
                        row.state = TurnState::Completed;
                        tx.finish(&row).unwrap();
                        Ok(((), true))
                    })
                    .await
                    .is_err()
                );
            } else {
                assert!(admitted.is_err());
            }
            // A browser read may still own a progress handle after its worker exits.
            let browser_read = core.progress(turn).unwrap();
            drop(worker);
            assert!(
                core.journal_with(move |_, tx| Ok((
                    tx.get(turn).unwrap().unwrap().state == TurnState::Interrupted,
                    false
                )))
                .await
                .unwrap(),
                "abandoned turn still running after write fault {fault}"
            );
            drop(browser_read);
            let disk = core.disk.lock().await;
            let tx = disk.begin().unwrap();
            assert!(tx.get(turn).unwrap().unwrap().state == TurnState::Interrupted);
        }
    }
}
