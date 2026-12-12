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
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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

const MAX_JOURNAL: usize = 32 * 1024 * 1024;
const MAX_SESSIONS: usize = 128;
const MAX_TURNS: usize = 128;
const MAX_PROMPT: usize = 24 * 1024;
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
const TRANSCRIPT_LIMIT: Error = (StatusCode::CONFLICT, "Workspace transcript limit reached");
const CONVERSATION_LIMIT: Error = (StatusCode::CONFLICT, "Workspace conversation limit reached");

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
    fn transcript_capacity(&self) -> Value {
        json!({"used": self.turns.len(), "limit": MAX_TURNS})
    }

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
            self.turns.len() <= MAX_TURNS,
            "Workspace turn limit exceeded"
        );
        let mut turn_ids = BTreeSet::new();
        let mut active = BTreeSet::new();
        for turn in &self.turns {
            ensure!(
                turn.id.get_version_num() == 4
                    && turn_ids.insert(turn.id)
                    && ids.contains(&turn.conversation)
                    && valid_prompt(&turn.text, turn.attachments)
                    && turn.reply.len() <= MAX_REPLY
                    && (turn.state != TurnState::Running
                        || turn.reply.is_empty()
                            && !turn.reply_truncated
                            && active.insert(turn.conversation)),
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

fn valid_agent(id: &str) -> bool {
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    id.len() <= 64
        && id.bytes().next().is_some_and(alnum)
        && id.bytes().all(|b| alnum(b) || b == b'-')
}

/// Archive the exact saved journal before changing the live one. The same
/// directory lock used by the server excludes a running gateway.
pub fn archive_transcript(
    directory: &std::path::Path,
    confirm: bool,
) -> Result<(usize, usize, Option<PathBuf>)> {
    super::validate_private_directory(directory)?;
    let disk = Disk::open(directory, "workspace.json", MAX_JOURNAL)?;
    let bytes = disk.read()?.context("No workspace journal exists yet")?;
    let mut doc: Document = serde_json::from_slice(&bytes).context("Invalid workspace journal")?;
    doc.validate(&doc.owner)?;
    ensure!(
        doc.turns
            .iter()
            .all(|turn| turn.state != TurnState::Running),
        "The transcript has an unsettled turn; start and stop the gateway cleanly before archiving"
    );
    let mut agents = BTreeSet::new();
    let direct: BTreeSet<_> = doc
        .conversations
        .iter()
        .rev()
        .filter(|row| !row.archived && agents.insert(&row.agent))
        .map(|row| row.id)
        .collect();
    let turns = doc.turns.len();
    let earlier = doc.conversations.len() - direct.len();
    if !confirm || turns == 0 && earlier == 0 {
        return Ok((turns, earlier, None));
    }
    doc.conversations.retain(|row| direct.contains(&row.id));
    for row in &mut doc.conversations {
        row.revision = row
            .revision
            .checked_add(1)
            .context("Invalid chat revision")?;
    }
    doc.turns.clear();
    doc.validate(&doc.owner)?;
    let updated = serde_json::to_vec(&doc)?;
    let name = format!("workspace-transcript-{}.json", Uuid::new_v4());
    disk.write_snapshot(&name, &bytes)
        .context("Could not confirm the archive; the live journal was not changed")?;
    let archive = directory.join(name);
    disk.write(&updated, false).with_context(|| {
        format!(
            "Could not confirm the live journal update; the original is preserved at {}",
            archive.display()
        )
    })?;
    Ok((turns, earlier, Some(archive)))
}

fn valid_title(title: &str) -> bool {
    !title.is_empty()
        && title == title.trim()
        && title.len() <= 240
        && !title.chars().any(char::is_control)
}

fn valid_prompt(text: &str, images: usize) -> bool {
    (!text.trim().is_empty() || images > 0)
        && images <= 4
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
    disk: Arc<Mutex<Disk>>,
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
    // All reads and writes re-admit the actual journal. No successful memory-only writes.
    async fn journal<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Document) -> Api<(T, bool)> + Send + 'static,
    ) -> Api<T> {
        self.journal_transaction(false, op).await
    }

    async fn journal_transaction<T: Send + 'static>(
        &self,
        settle: bool,
        op: impl FnOnce(&mut Document) -> Api<(T, bool)> + Send + 'static,
    ) -> Api<T> {
        let disk = self.disk.clone().lock_owned().await;
        // Check under the same lock used for publication. An already-started
        // blocking transaction keeps the guard even if its caller is dropped.
        if !settle && self.stopping.load(Ordering::Acquire) {
            return Err(STOPPING);
        }
        let config = self.config.clone();
        let turns = self.turns.clone();
        #[cfg(test)]
        let fault = self.write_fault.clone();
        tokio::task::spawn_blocking(move || {
            disk.confirm_pending_publication().map_err(|_| STORAGE)?;
            let bytes = disk.read().map_err(|_| STORAGE)?.ok_or(STORAGE)?;
            let mut doc: Document = serde_json::from_slice(&bytes).map_err(|_| STORAGE)?;
            doc.validate(&config.owner).map_err(|_| STORAGE)?;
            let save = |doc: &Document| -> Api<()> {
                doc.validate(&config.owner).map_err(|_| STORAGE)?;
                #[cfg(test)]
                let fault = fault.swap(0, std::sync::atomic::Ordering::SeqCst);
                #[cfg(test)]
                if fault == 1 {
                    return Err(STORAGE);
                }
                disk.write(&serde_json::to_vec(doc).map_err(|_| STORAGE)?, false)
                    .map_err(|_| STORAGE)?;
                #[cfg(test)]
                if fault == 2 {
                    return Err(STORAGE);
                }
                Ok(())
            };
            // Browser requests can retain progress handles, but only the turn
            // task owns its registration. Recover results before lost workers.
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
            let mut recovered = false;
            for (id, result) in &pending {
                let row = doc
                    .turns
                    .iter_mut()
                    .find(|row| row.id == *id)
                    .ok_or(STORAGE)?;
                if row.state == TurnState::Running {
                    row.state = result.state;
                    row.reply.clone_from(&result.reply);
                    row.reply_truncated = result.reply_truncated;
                    recovered = true;
                } else if row.state != result.state
                    || row.reply != result.reply
                    || row.reply_truncated != result.reply_truncated
                {
                    return Err(STORAGE);
                }
            }
            recovered |= interrupt_abandoned(&mut doc, &live);
            if recovered {
                save(&doc)?;
            }
            if !pending.is_empty() {
                let mut turns = turns.lock().unwrap();
                for id in pending.keys() {
                    turns.pending.remove(id);
                }
            }
            let (output, changed) = op(&mut doc)?;
            if changed {
                save(&doc)?;
            }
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

fn interrupt_abandoned(doc: &mut Document, live: &BTreeSet<Uuid>) -> bool {
    let mut changed = false;
    for turn in &mut doc.turns {
        if turn.state == TurnState::Running && !live.contains(&turn.id) {
            turn.state = TurnState::Interrupted;
            changed = true;
        }
    }
    changed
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
        let disk = Disk::open(&config.directory, "workspace.json", MAX_JOURNAL)?;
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
        if let Some(bytes) = disk.read()? {
            let mut doc: Document =
                serde_json::from_slice(&bytes).context("Invalid workspace journal")?;
            doc.validate(&config.owner)?;
            if interrupt_abandoned(&mut doc, &BTreeSet::new()) {
                disk.write(&serde_json::to_vec(&doc)?, false)?;
            } else {
                disk.sync_directory()?;
            }
        } else {
            let doc = Document {
                version: 1,
                owner: config.owner.clone(),
                settings: Settings {
                    revision: 1,
                    default_agent: None,
                    show_live_progress: true,
                },
                conversations: Vec::new(),
                turns: Vec::new(),
            };
            disk.write(&serde_json::to_vec(&doc)?, true)?;
        }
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
                post(send).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
            )
            .route("/api/conversations", get(list))
            .route("/api/conversations/{id}", get(open))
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
                app.journal_transaction(true, |_| Ok(((), false))).await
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

async fn workspace(State(app): State<App>) -> Json<Value> {
    let agent_options: BTreeMap<_, _> = app.agents.iter().map(|(id, bridge)| {
        let limits = &bridge.config["web"]["attachments"];
        let images = if limits["enabled"] == true {
            json!({
                "maxFiles": limits["maxFilesPerMessage"].as_u64().unwrap_or(1).min(4),
                "maxBytes": limits["maxFileBytes"].as_u64().unwrap_or(5 * 1024 * 1024).min(5 * 1024 * 1024),
                "mimeTypes": crate::config::strings(limits, "allowedMimeTypes").into_iter().filter(|mime| matches!(mime.as_str(), "image/jpeg" | "image/png" | "image/webp")).collect::<Vec<_>>(),
            })
        } else { Value::Null };
        (id, json!({"images": images}))
    }).collect();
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

async fn chat(State(app): State<App>, Path(agent): Path<String>) -> Api<Json<Value>> {
    if !app.agents.contains_key(&agent) {
        return Err(NOT_FOUND);
    }
    detail(&app, move |doc| {
        if let Some(row) = direct_chat(doc, &agent) {
            conversation_detail(doc, row)
        } else {
            Ok((
                json!({"id": null, "agent": agent, "title": agent, "archived": false,
                "revision": 0, "turns": []}),
                None,
            ))
        }
    })
    .await
}

async fn open(State(app): State<App>, Path(id): Path<Uuid>) -> Api<Json<Value>> {
    let agents = app.agents.clone();
    detail(&app, move |doc| {
        let row = doc
            .conversations
            .iter()
            .find(|row| row.id == id && agents.contains_key(&row.agent))
            .ok_or(NOT_FOUND)?;
        conversation_detail(doc, row)
    })
    .await
}

fn conversation_detail(doc: &Document, row: &Conversation) -> Api<(Value, Option<Uuid>)> {
    let mut value = summary(row);
    let turns: Vec<_> = doc
        .turns
        .iter()
        .filter(|turn| turn.conversation == row.id)
        .collect();
    let latest = turns.last().map(|turn| turn.id);
    value["turns"] = serde_json::to_value(turns).map_err(|_| STORAGE)?;
    Ok((value, latest))
}

async fn detail(
    app: &Core,
    read: impl FnOnce(&Document) -> Api<(Value, Option<Uuid>)> + Send + 'static,
) -> Api<Json<Value>> {
    let (mut value, latest) = app
        .journal(move |doc| {
            let (mut value, latest) = read(doc)?;
            value["transcriptCapacity"] = doc.transcript_capacity();
            Ok(((value, latest), false))
        })
        .await?;
    let sink = latest.and_then(|turn| app.progress(turn));
    value["progress"] = if let Some(sink) = sink {
        sink.snapshot().await
    } else {
        Value::Null
    };
    if value["progress"].is_null()
        && let Some(latest) = latest
    {
        let turns = app.turns.lock().unwrap();
        if let Some((_, log)) = turns.recent_activity.iter().find(|(id, _)| *id == latest) {
            value["recentActivity"] = log.view();
        }
    }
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

#[derive(Default)]
struct Workers {
    active: BTreeMap<Uuid, Arc<TurnSink>>,
    pending: BTreeMap<Uuid, TerminalResult>,
    recent_activity: VecDeque<(Uuid, ActivityLog)>,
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
) -> Response {
    match submit_turn(app, agent, input).await {
        Ok(accepted) => accepted.into_response(),
        Err(error) => {
            let mut response = error.into_response();
            let code = match error {
                TRANSCRIPT_LIMIT => Some("transcript-limit"),
                CONVERSATION_LIMIT => Some("conversation-limit"),
                _ => None,
            };
            if let Some(code) = code {
                response
                    .headers_mut()
                    .insert("x-workspace-conflict", HeaderValue::from_static(code));
            }
            response
        }
    }
}

async fn submit_turn(app: App, agent: String, input: NewTurn) -> Api<(StatusCode, Json<Turn>)> {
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
        match reserve(
            &core,
            agent,
            bridge.config["web"]["attachments"].clone(),
            turn_id,
            input,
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
    turn_id: Uuid,
    input: NewTurn,
) -> Api<(Turn, Vec<Value>)> {
    core.journal(move |doc| {
        let existing = direct_chat(doc, &agent);
        let id = existing.map(|row| row.id);
        if existing.map_or(0, |row| row.revision) != input.revision
            || id.is_some_and(|id| {
                doc.turns
                    .iter()
                    .any(|turn| turn.conversation == id && turn.state == TurnState::Running)
            })
        {
            return Err(CONFLICT);
        }
        if doc.turns.len() >= MAX_TURNS {
            return Err(TRANSCRIPT_LIMIT);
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
                .is_none_or(|data| data.len() > (5usize * 1024 * 1024).div_ceil(3) * 4)
        }) {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "Attachment exceeds the workspace format or size limit",
            ));
        }
        let text = input.text.trim().to_owned();
        if !valid_prompt(&text, images.len()) {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                "Enter a message or attach an allowed image",
            ));
        }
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
                return Err(CONVERSATION_LIMIT);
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
        doc.turns.push(turn.clone());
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
        turns.recent_activity.push_back((turn.id, activity));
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
    app.journal(move |doc| {
        if !doc
            .conversations
            .iter()
            .any(|row| row.id == id && agents.contains_key(&row.agent))
        {
            return Err(NOT_FOUND);
        }
        let row = doc
            .turns
            .iter()
            .find(|row| row.id == turn && row.conversation == id)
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
    app.journal(move |doc| {
        if !doc
            .conversations
            .iter()
            .any(|row| row.id == id && agents.contains_key(&row.agent))
        {
            return Err(NOT_FOUND);
        }
        let row = doc
            .turns
            .iter()
            .find(|row| row.id == turn && row.conversation == id)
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
    async fn settings_read_and_noop_cannot_confirm_unsynced_revision() {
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
        core.disk.lock().await.fail_next_directory_sync();
        assert_eq!(
            save_settings(State(app.clone()), setting(1)).await.err(),
            Some(STORAGE)
        );
        core.disk.lock().await.fail_next_directory_sync();
        assert_eq!(
            settings(State(app.clone())).await.err(),
            Some(STORAGE),
            "read exposed an unsynced revision"
        );
        core.disk.lock().await.fail_next_directory_sync();
        assert_eq!(
            save_settings(State(app.clone()), setting(2)).await.err(),
            Some(STORAGE),
            "no-op save acknowledged an unsynced revision"
        );
        let Json(saved) = settings(State(app)).await.unwrap();
        assert_eq!(saved.revision, 2);
        assert!(!saved.show_live_progress);
    }

    #[tokio::test]
    async fn settings_admitted_before_stop_cannot_write_after_final_settlement() {
        let (_dir, workspace) = fixture();
        let core = workspace.core.clone();
        let before = core.disk.lock().await.read().unwrap().unwrap();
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
            core.disk.lock().await.read().unwrap().unwrap(),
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
        core.journal(move |doc| {
            doc.conversations.push(Conversation {
                id: conversation,
                agent: "fixture".into(),
                title: "Notes".into(),
                archived: false,
                revision: 2,
                creation: None,
            });
            doc.turns.push(Turn {
                id: turn,
                conversation,
                state: TurnState::Running,
                text: "Fixture".into(),
                attachments: 0,
                reply: String::new(),
                reply_truncated: false,
            });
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
            .journal(|doc| Ok((doc.turns[0].clone(), false)))
            .await
            .unwrap();
        assert!(
            settled.state == TurnState::Completed,
            "known backend completion was lost after a journal fault"
        );
        assert_eq!(settled.reply, "Actual reply");
    }

    #[tokio::test]
    async fn first_send_does_not_acknowledge_or_repeat_unsynced_admission() {
        let (_dir, workspace) = fixture();
        let core = workspace.core;
        let input = || NewTurn {
            revision: 0,
            text: "Notes".into(),
            images: Value::Null,
        };
        let first = Uuid::new_v4();
        let attempt = |turn| reserve(&core, "fixture".into(), Value::Null, turn, input());
        core.disk.lock().await.fail_next_directory_sync();
        assert_eq!(attempt(first).await.err(), Some(STORAGE));
        core.disk.lock().await.fail_next_directory_sync();
        assert_eq!(attempt(Uuid::new_v4()).await.err(), Some(STORAGE));
        assert_eq!(attempt(Uuid::new_v4()).await.err(), Some(CONFLICT));
        let bytes = core.disk.lock().await.read().unwrap().unwrap();
        let doc: Document = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(doc.conversations.len(), 1);
        assert_eq!(doc.turns.len(), 1);
        assert_eq!(doc.turns[0].id, first);
        assert_eq!(doc.turns[0].conversation, doc.conversations[0].id);
        assert!(doc.turns[0].state == TurnState::Interrupted);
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
                .journal(move |doc| {
                    doc.conversations.push(Conversation {
                        id: conversation,
                        agent: "fixture".into(),
                        title: "Notes".into(),
                        archived: false,
                        revision: 2,
                        creation: None,
                    });
                    doc.turns.push(Turn {
                        id: turn,
                        conversation,
                        state: TurnState::Running,
                        text: "Fixture".into(),
                        attachments: 0,
                        reply: String::new(),
                        reply_truncated: false,
                    });
                    Ok(((), true))
                })
                .await;
            if fault == 1 {
                admitted.unwrap();
                core.write_fault.store(fault, Ordering::SeqCst);
                assert!(
                    core.journal(|doc| {
                        doc.turns[0].state = TurnState::Completed;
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
                core.journal(|doc| Ok((doc.turns[0].state == TurnState::Interrupted, false)))
                    .await
                    .unwrap(),
                "abandoned turn still running after write fault {fault}"
            );
            drop(browser_read);
            let bytes = core.disk.lock().await.read().unwrap().unwrap();
            let doc: Document = serde_json::from_slice(&bytes).unwrap();
            assert!(doc.turns[0].state == TurnState::Interrupted);
        }
    }
}
