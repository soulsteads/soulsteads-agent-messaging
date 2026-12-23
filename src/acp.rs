//! ACP client, transport coordination and request dispatch.

mod output;
mod process;
mod session;

pub(crate) const STDIO_FRAME_MAX_BYTES: usize = 2 * 1024 * 1024;

use crate::goal_status;
use output::collect_output;
use process::terminate_owned_group;

use agent_client_protocol::{
    Agent, ConnectionTo, JsonRpcMessage, Lines, Responder, UntypedMessage,
};
use anyhow::{Context, Result, bail};

#[derive(Debug)]
pub(crate) struct PromptRateLimited;

impl std::fmt::Display for PromptRateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The model router rate limit was reached. Please try again shortly.")
    }
}

impl std::error::Error for PromptRateLimited {}

fn is_prompt_rate_limited(method: &str, data: Option<&Value>) -> bool {
    method == "session/prompt"
        && data
            .and_then(|data| data.pointer("/error/code"))
            .and_then(Value::as_str)
            == Some("provider_rate_limited")
}

#[cfg(test)]
mod prompt_rate_limit_tests {
    use super::*;

    #[test]
    fn only_the_typed_prompt_error_can_select_the_rate_limit_notice() {
        let limited = json!({"error":{"code":"provider_rate_limited","message":"not trusted"}});
        assert!(is_prompt_rate_limited("session/prompt", Some(&limited)));
        assert!(!is_prompt_rate_limited("session/load", Some(&limited)));
        assert!(!is_prompt_rate_limited("session/prompt", None));
        let unrelated =
            json!({"error":{"code":"provider_error","message":"provider_rate_limited"}});
        assert!(!is_prompt_rate_limited("session/prompt", Some(&unrelated)));
        assert_eq!(
            PromptRateLimited.to_string(),
            "The model router rate limit was reached. Please try again shortly."
        );
    }
}
use futures::StreamExt;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::process::ChildStdin;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{Mutex, broadcast, mpsc, oneshot, watch},
};

#[derive(Clone)]
pub struct Options {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub inherit_env: bool,
    pub timeout: Duration,
}
pub(crate) struct PermissionRequest {
    pub params: Value,
    pub current: Arc<AtomicBool>,
    pub reply: oneshot::Sender<Value>,
}
const APPROVAL_WAIT_CAP: Duration = Duration::from_secs(45 * 60);
#[derive(Clone, Copy, Default)]
struct ApprovalTime {
    elapsed: Duration,
    since: Option<tokio::time::Instant>,
}
impl ApprovalTime {
    fn total(self, now: tokio::time::Instant) -> Duration {
        self.elapsed
            + self
                .since
                .map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }
}
// Credit only the union of live decision waits, never permission reply writes.
struct RequestDeadline {
    started: tokio::time::Instant,
    budget: Duration,
    baseline: Duration,
    clock: Option<watch::Receiver<ApprovalTime>>,
}
impl RequestDeadline {
    fn new(budget: Duration, clock: Option<watch::Receiver<ApprovalTime>>) -> Self {
        let started = tokio::time::Instant::now();
        let baseline = clock
            .as_ref()
            .map_or(Duration::ZERO, |clock| clock.borrow().total(started));
        Self {
            started,
            budget,
            baseline,
            clock,
        }
    }
    async fn wait<F: std::future::Future>(mut self, future: F) -> Option<F::Output> {
        tokio::pin!(future);
        loop {
            let now = tokio::time::Instant::now();
            let credit = self.clock.as_mut().map_or(Duration::ZERO, |clock| {
                let time = *clock.borrow_and_update();
                if time.since.is_some() {
                    APPROVAL_WAIT_CAP
                } else {
                    time.total(now)
                        .saturating_sub(self.baseline)
                        .min(APPROVAL_WAIT_CAP)
                }
            });
            let deadline = self.started + self.budget + credit;
            tokio::select! {
                biased;
                result = &mut future => return Some(result),
                _ = tokio::time::sleep_until(deadline) => return None,
                _ = async { match self.clock.as_mut() {
                    Some(clock) => { let _ = clock.changed().await; },
                    None => std::future::pending::<()>().await,
                }} => {},
            }
        }
    }
}
struct Permissions {
    generation: u64,
    handler: Option<mpsc::Sender<PermissionRequest>>,
    seen: std::collections::HashSet<String>,
    pending: HashMap<String, (Arc<AtomicBool>, oneshot::Sender<()>)>,
    waiting: std::collections::HashSet<String>,
    clock: watch::Sender<ApprovalTime>,
}
impl Default for Permissions {
    fn default() -> Self {
        Self {
            generation: 0,
            handler: None,
            seen: Default::default(),
            pending: Default::default(),
            waiting: Default::default(),
            clock: watch::channel(ApprovalTime::default()).0,
        }
    }
}
impl Permissions {
    fn begin_wait(&mut self, key: &str) {
        if self.waiting.insert(key.to_owned()) && self.waiting.len() == 1 {
            let mut time = *self.clock.borrow();
            time.since = Some(tokio::time::Instant::now());
            self.clock.send_replace(time);
        }
    }
    fn end_wait(&mut self, key: &str) {
        if self.waiting.remove(key) && self.waiting.is_empty() {
            self.end_all_waits();
        }
    }
    fn end_all_waits(&mut self) {
        self.waiting.clear();
        let mut time = *self.clock.borrow();
        if time.since.is_some() {
            time.elapsed = time.total(tokio::time::Instant::now());
            time.since = None;
            self.clock.send_replace(time);
        }
    }
    fn clear(&mut self) {
        self.end_all_waits();
        self.generation += 1;
        self.handler = None;
        self.seen.clear();
        for (_, (current, cancel)) in self.pending.drain() {
            current.store(false, Ordering::SeqCst);
            let _ = cancel.send(());
        }
    }
}
pub(crate) struct PermissionGuard(std::sync::Weak<Inner>, u64);
impl Drop for PermissionGuard {
    fn drop(&mut self) {
        if let Some(inner) = self.0.upgrade() {
            let mut permissions = inner.permissions.lock().unwrap();
            if permissions.generation == self.1 {
                permissions.clear();
            }
        }
    }
}
struct PermissionWrite {
    generation: u64,
    current: Arc<AtomicBool>,
    done: oneshot::Sender<std::result::Result<(), String>>,
}
// Legacy ACP modes can be a view of a config select (permission modes or Pi
// thinking levels). Keep that view current when its existing choices match.
fn replace_config_options(state: &mut State, options: Vec<Value>) {
    let mode_ids = state.modes["availableModes"]
        .as_array()
        .map(|modes| {
            modes
                .iter()
                .filter_map(|mode| mode["id"].as_str())
                .collect::<std::collections::BTreeSet<_>>()
        })
        .unwrap_or_default();
    let mirrored = if mode_ids.is_empty() {
        None
    } else {
        state
            .config_options
            .iter()
            .find(|option| {
                option["options"].as_array().is_some_and(|choices| {
                    choices
                        .iter()
                        .filter_map(|choice| choice["value"].as_str())
                        .collect::<std::collections::BTreeSet<_>>()
                        == mode_ids
                })
            })
            .and_then(|option| option["id"].as_str())
            .map(str::to_owned)
    };
    if let Some(option) = mirrored.and_then(|id| options.iter().find(|option| option["id"] == id))
        && let Some(choices) = option["options"].as_array()
    {
        state.modes = serde_json::json!({"currentModeId":option["currentValue"],"availableModes":choices.iter().map(|choice|serde_json::json!({"id":choice["value"],"name":choice["name"],"description":choice["description"]})).collect::<Vec<_>>()});
    }
    state.config_options = options;
}

// Only the built-in single-run backend uses this ephemeral transport FIFO.
#[derive(Default)]
struct SerialFollowups {
    enabled: bool,
    accepting: bool,
    generation: u64,
    active_generation: Option<u64>,
    pending: VecDeque<String>,
}
impl SerialFollowups {
    fn discard(&mut self) {
        self.accepting = false;
        self.active_generation = None;
        self.pending.clear();
    }
}

struct Inner {
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    connection: std::sync::OnceLock<ConnectionTo<Agent>>,
    stop: watch::Sender<bool>,
    requests: tokio::sync::Semaphore,
    permission_writes: std::sync::Mutex<HashMap<String, PermissionWrite>>,
    cancel_writes: std::sync::Mutex<VecDeque<oneshot::Sender<std::result::Result<(), String>>>>,
    cancel_gate: Mutex<()>,
    child: Mutex<Child>,
    stdout_closed: AtomicBool,
    closed: AtomicBool,
    closed_reason: std::sync::Mutex<Option<String>>,
    active: AtomicBool,
    followups: AtomicUsize,
    serial_followups: std::sync::Mutex<SerialFollowups>,
    goal_status: AtomicBool,
    goal_prompt: std::sync::Mutex<Option<goal_status::Active>>,
    state: Mutex<State>,
    events: broadcast::Sender<Value>,
    options: Options,
    mcp_servers: Vec<Value>,
    history: std::sync::Mutex<Option<History>>,
    permissions: std::sync::Mutex<Permissions>,
    #[cfg(test)]
    shutdown_failure: AtomicBool,
}
impl Drop for Inner {
    fn drop(&mut self) {
        self.stop.send_replace(true);
        let _ = terminate_owned_group(self.child.get_mut());
    }
}

#[derive(Default)]
struct History {
    updates: Vec<Value>,
    bytes: usize,
    overflow: bool,
}
#[derive(Default)]
struct State {
    session: Option<String>,
    config_options: Vec<Value>,
    commands: Vec<Value>,
    early_commands: HashMap<String, Vec<Value>>,
    capabilities: Value,
    stop_reason: Option<String>,
    modes: Value,
    collected_text: String,
    text_boundary_pending: bool,
    collector_error: Option<String>,
    output: Output,
}
#[derive(Clone, Debug, Default)]
pub struct Output {
    pub raw_chars: usize,
    pub chunks: usize,
    pub tool_calls: usize,
    pub had_tool_activity: bool,
    pub had_server_request: bool,
    pub image_count: usize,
    pub images: Vec<InlineImage>,
    pub tool_results: String,
    pub output_lost: bool,
    pub collector_closed: bool,
    seen_tools: std::collections::HashSet<[u8; 32]>,
}
#[derive(Clone, Debug)]
pub struct InlineImage {
    pub path: String,
    pub alt: Option<String>,
}
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}
#[derive(Debug)]
pub struct Response {
    pub text: String,
    pub stop_reason: Option<String>,
    pub output: Output,
}
impl Client {
    pub(crate) fn permission_handler(
        &self,
    ) -> (mpsc::Receiver<PermissionRequest>, PermissionGuard) {
        let (sender, receiver) = mpsc::channel(32);
        let mut permissions = self.inner.permissions.lock().unwrap();
        permissions.clear();
        permissions.handler = Some(sender);
        (
            receiver,
            PermissionGuard(Arc::downgrade(&self.inner), permissions.generation),
        )
    }
    pub async fn inline_images(&self) -> Vec<InlineImage> {
        self.inner.state.lock().await.output.images.clone()
    }
    pub async fn prompt_observation(&self) -> (Output, Option<String>, Value) {
        let state = self.inner.state.lock().await;
        let mut output = state.output.clone();
        output.collector_closed = !self.inner.active.load(Ordering::SeqCst);
        let model = state
            .config_options
            .iter()
            .find(|option| option["id"] == "model" || option["category"] == "model")
            .map(|option| option["currentValue"].clone())
            .unwrap_or(Value::Null);
        (output, state.stop_reason.clone(), model)
    }
    pub async fn connect(options: Options) -> Result<Self> {
        Self::connect_with_servers(options, vec![]).await
    }
    pub async fn connect_with_servers(options: Options, mcp_servers: Vec<Value>) -> Result<Self> {
        Self::connect_scoped(options, mcp_servers, false).await
    }
    pub(crate) async fn connect_scoped(
        options: Options,
        mcp_servers: Vec<Value>,
        goal_status: bool,
    ) -> Result<Self> {
        if mcp_servers.len() > 32 {
            bail!("Too many MCP servers");
        }
        let mut command = Command::new(&options.command);
        #[cfg(unix)]
        command.process_group(0);
        command
            .args(&options.args)
            .current_dir(&options.cwd)
            .kill_on_drop(true)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if !options.inherit_env {
            command.env_clear();
            for (key, value) in std::env::vars() {
                if [
                    "PATH",
                    "HOME",
                    "CODEX_HOME",
                    "CLAUDE_CONFIG_DIR",
                    "PI_CODING_AGENT_DIR",
                    "PI_CODING_AGENT_SESSION_DIR",
                    "XDG_CONFIG_HOME",
                    "XDG_DATA_HOME",
                    "XDG_CACHE_HOME",
                    "TMPDIR",
                    "TMP",
                    "TEMP",
                    "LANG",
                    "TERM",
                    "SHELL",
                    "USER",
                    "LOGNAME",
                    "SystemRoot",
                    "WINDIR",
                    "PATHEXT",
                    "COMSPEC",
                    "USERPROFILE",
                    "APPDATA",
                    "LOCALAPPDATA",
                    "HTTP_PROXY",
                    "HTTPS_PROXY",
                    "ALL_PROXY",
                    "NO_PROXY",
                    "http_proxy",
                    "https_proxy",
                    "all_proxy",
                    "no_proxy",
                    "NODE_EXTRA_CA_CERTS",
                    "SSL_CERT_FILE",
                    "SSL_CERT_DIR",
                ]
                .contains(&key.as_str())
                    || key.starts_with("LC_")
                {
                    command.env(key, value);
                }
            }
        }
        command.envs(&options.env);
        let mut child = command
            .spawn()
            .context("starting configured ACP executable")?;
        let stdin = child.stdin.take().context("ACP stdin unavailable")?;
        let stdout = child.stdout.take().context("ACP stdout unavailable")?;
        let stderr = child.stderr.take().context("ACP stderr unavailable")?;
        let (events, _) = broadcast::channel(256);
        let (stop, mut stopped) = watch::channel(false);
        let stdin = Arc::new(Mutex::new(Some(stdin)));
        let inner = Arc::new(Inner {
            #[cfg(test)]
            shutdown_failure: AtomicBool::new(false),
            stdin: stdin.clone(),
            connection: Default::default(),
            stop,
            requests: tokio::sync::Semaphore::new(128),
            permission_writes: Default::default(),
            cancel_writes: Default::default(),
            cancel_gate: Mutex::new(()),
            child: Mutex::new(child),
            stdout_closed: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            closed_reason: Default::default(),
            active: AtomicBool::new(false),
            followups: AtomicUsize::new(0),
            serial_followups: Default::default(),
            goal_status: AtomicBool::new(false),
            goal_prompt: Default::default(),
            state: Mutex::new(State::default()),
            events,
            options,
            mcp_servers,
            history: std::sync::Mutex::new(None),
            permissions: std::sync::Mutex::new(Permissions::default()),
        });
        // The SDK owns JSON-RPC IDs, response routing, errors and dispatch ordering.
        // Lines lets us retain the bridge's bounded stdio frames and write gate.
        let read_inner = Arc::downgrade(&inner);
        let incoming = futures::stream::try_unfold(
            (BufReader::new(stdout), VecDeque::<String>::new()),
            move |(mut reader, mut responses)| {
                let weak = read_inner.clone();
                async move {
                    loop {
                        if !reader.buffer().contains(&b'\n')
                            && let Some(line) = responses.pop_front()
                        {
                            return Ok(Some((line, (reader, responses))));
                        }
                        let mut bytes = Vec::new();
                        let count = (&mut reader)
                            .take(STDIO_FRAME_MAX_BYTES as u64 + 1)
                            .read_until(b'\n', &mut bytes)
                            .await;
                        if matches!(count, Ok(0) | Err(_))
                            && let Some(inner) = weak.upgrade()
                        {
                            // Record disconnect before the SDK wakes failed requests.
                            // Buffered terminal responses still drain normally.
                            inner.stdout_closed.store(true, Ordering::SeqCst);
                        }
                        let count = count?;
                        if count == 0 {
                            return Ok(responses
                                .pop_front()
                                .map(|line| (line, (reader, responses))));
                        }
                        if bytes.len() > STDIO_FRAME_MAX_BYTES {
                            if let Some(inner) = weak.upgrade() {
                                inner.close("ACP frame exceeded limit").await;
                            }
                            return Err(std::io::Error::other("ACP frame exceeded limit"));
                        }
                        let line = String::from_utf8(bytes).map_err(std::io::Error::other)?;
                        // Some agents flush the last chunk after their terminal reply.
                        // Drain complete buffered notifications before yielding replies;
                        // the SDK still owns all ID matching and response dispatch.
                        let response = serde_json::from_str::<Value>(&line).is_ok_and(|value| {
                            value.is_object()
                                && value.get("method").is_none()
                                && value.get("id").is_some()
                        });
                        if response {
                            if responses.len() >= 128 {
                                return Err(std::io::Error::other("ACP response queue full"));
                            }
                            responses.push_back(line);
                        } else {
                            return Ok(Some((line, (reader, responses))));
                        }
                    }
                }
            },
        )
        .boxed();
        let wire_inner = Arc::downgrade(&inner);
        let outgoing = Box::pin(futures::sink::unfold(
            stdin,
            move |stdin, mut line: String| {
                let weak = wire_inner.clone();
                async move {
                    if line.len() > STDIO_FRAME_MAX_BYTES {
                        if let Some(inner) = weak.upgrade() {
                            inner.close("ACP frame exceeded limit").await;
                        }
                        return Err(std::io::Error::other("ACP frame exceeded limit"));
                    }
                    let mut input = stdin.lock().await;
                    let mut value: Value =
                        serde_json::from_str(&line).map_err(std::io::Error::other)?;
                    let inner = weak.upgrade();
                    let permission = inner.as_ref().and_then(|inner| {
                        inner
                            .permission_writes
                            .lock()
                            .unwrap()
                            .remove(&value["id"].to_string())
                    });
                    if let (Some(inner), Some(permission)) = (&inner, &permission) {
                        let valid = inner.permissions.lock().unwrap().generation
                            == permission.generation
                            && permission.current.load(Ordering::SeqCst)
                            && inner.active.load(Ordering::SeqCst)
                            && !inner.closed.load(Ordering::SeqCst);
                        if !valid {
                            value["result"]["outcome"] =
                                crate::connectors::matrix_permissions::cancelled();
                            line = value.to_string();
                        }
                    }
                    let cancel = value["method"] == "session/cancel" && value.get("id").is_none();
                    let result = {
                        let writer = input.as_mut().ok_or_else(|| {
                            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "ACP stdin closed")
                        })?;
                        async {
                            writer.write_all(line.as_bytes()).await?;
                            writer.write_all(b"\n").await?;
                            writer.flush().await
                        }
                        .await
                    };
                    let receipt = result.as_ref().map(|_| ()).map_err(ToString::to_string);
                    if let Some(permission) = permission {
                        let _ = permission.done.send(receipt.clone());
                    }
                    if cancel
                        && let Some(inner) = inner
                        && let Some(done) = inner.cancel_writes.lock().unwrap().pop_front()
                    {
                        let _ = done.send(receipt);
                        // A failed cancel notification must not discard a response
                        // still arriving on the independent stdout direction.
                        return Ok(stdin.clone());
                    }
                    result?;
                    drop(input);
                    Ok::<_, std::io::Error>(stdin)
                }
            },
        ));
        let weak = Arc::downgrade(&inner);
        let updates = weak.clone();
        let requests = weak.clone();
        let (ready, connected) = oneshot::channel();
        tokio::spawn(async move {
            let result = agent_client_protocol::Client
                .builder()
                .on_receive_notification(
                    async move |message: UntypedMessage, _cx| {
                        if let Some(inner) = updates.upgrade() {
                            inner
                                .handle_update(
                                    json!({"method":message.method,"params":message.params}),
                                )
                                .await;
                        }
                        Ok(())
                    },
                    agent_client_protocol::on_receive_notification!(),
                )
                .on_receive_request(
                    async move |message: UntypedMessage, responder: Responder<Value>, _cx| {
                        if let Some(inner) = requests.upgrade() {
                            if inner.active.load(Ordering::SeqCst) {
                                inner.state.lock().await.output.had_server_request = true;
                            }
                            if message.method == "session/request_permission" {
                                inner.permission_request(message.params, responder).await;
                                return Ok(());
                            }
                        }
                        responder
                            .respond_with_error(agent_client_protocol::Error::method_not_found())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_with(Lines::new(outgoing, incoming), async move |connection| {
                    let _ = ready.send(connection.clone());
                    tokio::select! {
                        _ = stopped.changed() => {},
                        _ = connection.incoming_closed() => {},
                    }
                    Ok(())
                })
                .await;
            if let Some(inner) = weak.upgrade() {
                let message = result.err().map_or_else(
                    || "ACP process closed".into(),
                    |error| format!("ACP process closed: {error}"),
                );
                inner.close(&message).await;
                // Explicit shutdown holds this lock throughout graceful exit
                // and reap, so this cannot preempt the peer's child cleanup.
                // Other fatal close paths still need to stop their owned group.
                let _ = terminate_owned_group(&mut *inner.child.lock().await);
            }
        });
        inner
            .connection
            .set(connected.await.context("ACP SDK connection closed")?)
            .ok();
        tokio::spawn(async move {
            let mut stderr = stderr;
            let mut buffer = [0; 4096];
            while matches!(stderr.read(&mut buffer).await, Ok(count) if count > 0) {}
        });
        let client = Self { inner };
        let mut params = json!({
            "protocolVersion": 1,
            "clientCapabilities": {
                "fs": {"readTextFile": false, "writeTextFile": false},
                "terminal": false
            }
        });
        if goal_status {
            params["clientCapabilities"]["_meta"][goal_status::KEY] = goal_status::capability();
        }
        let initialized = client.request("initialize", params).await;
        let initialized = match initialized {
            Ok(initialized) => initialized,
            Err(error) => {
                let _ = client.shutdown().await;
                return Err(error);
            }
        };
        if initialized["protocolVersion"] != 1 {
            client.shutdown().await?;
            bail!("ACP agent did not negotiate protocol version 1");
        }
        client.inner.goal_status.store(
            goal_status
                && initialized["agentCapabilities"]["_meta"][goal_status::KEY]
                    == goal_status::capability(),
            Ordering::SeqCst,
        );
        client.inner.state.lock().await.capabilities = initialized["agentCapabilities"].clone();
        Ok(client)
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.inner.events.subscribe()
    }
    pub fn working_directory(&self) -> &std::path::Path {
        &self.inner.options.cwd
    }
    pub fn accepts_followups(&self) -> bool {
        self.inner.active.load(Ordering::SeqCst)
    }
    pub(crate) fn transport_closed(&self) -> bool {
        self.inner.stdout_closed.load(Ordering::SeqCst) || self.inner.closed.load(Ordering::SeqCst)
    }
    /// Enable before admitting prompts; generic ACP keeps concurrent steering.
    pub fn enable_serial_followups(&self) {
        self.inner.serial_followups.lock().unwrap().enabled = true;
    }
    pub fn queues_followups(&self) -> bool {
        self.inner.serial_followups.lock().unwrap().enabled
    }
    pub(crate) fn steer_generation(&self) -> Option<u64> {
        let queue = self.inner.serial_followups.lock().unwrap();
        if queue.enabled && queue.accepting {
            queue.active_generation
        } else {
            None
        }
    }

    pub(crate) async fn steer(&self, text: &str, generation: u64) -> String {
        const NO_RUN: &str = "No active Harness run in this Matrix thread.";
        const LOOKUP_FAILED: &str =
            "Could not verify the active Harness run. No correction was submitted.";
        let (session, limit) = {
            let state = self.inner.state.lock().await;
            let cap = &state.capabilities["_meta"]["soulsteads/steer"];
            let limit = cap["maxBytes"].as_u64().unwrap_or(0).min(8192);
            if cap["version"] != 1 || limit == 0 {
                return "This Harness connection does not advertise steering support.".to_owned();
            }
            (state.session.clone(), limit)
        };
        if text.trim().is_empty() || text.len() as u64 > limit {
            return "Correction is blank or exceeds the Harness steering limit.".to_owned();
        }
        if self.steer_generation() != Some(generation) {
            return NO_RUN.to_owned();
        }
        let Some(session) = session else {
            return NO_RUN.to_owned();
        };
        let target = tokio::time::timeout(
            Duration::from_secs(3),
            self.request("_soulsteads/steer-status", json!({"sessionId":session})),
        )
        .await;
        let Ok(Ok(target)) = target else {
            return LOOKUP_FAILED.to_owned();
        };
        if target["sessionId"] != session {
            return LOOKUP_FAILED.to_owned();
        }
        if target["state"] == "idle" {
            return NO_RUN.to_owned();
        }
        let Some(run) = target["runId"]
            .as_str()
            .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        else {
            return LOOKUP_FAILED.to_owned();
        };
        if target["state"] != "active" {
            return LOOKUP_FAILED.to_owned();
        }
        let id = uuid::Uuid::new_v4().to_string();
        let acknowledged = tokio::time::timeout(
            Duration::from_secs(3),
            self.request_controlled(
                "_soulsteads/steer",
                json!({"sessionId":session,"runId":run,"followupId":id,"text":text}),
                None,
                Some(generation),
            ),
        )
        .await;
        match acknowledged {
            Ok(Ok(value))
                if value["sessionId"] == session
                    && value["runId"] == run
                    && value["followupId"] == id
                    && value["state"] == "queued" =>
            {
                format!(
                    "Correction queued (ID: {id}). It has not been confirmed applied. A Harness operator can check its status using this ID and the original session ID."
                )
            }
            _ => {
                "Harness did not confirm the correction. It was not retried or sent as a new prompt.".to_owned()
            }
        }
    }

    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        self.request_controlled(method, params, None, None).await
    }
    async fn request_controlled(
        &self,
        method: &str,
        params: Value,
        control: Option<&crate::backend::PromptControl>,
        steer_generation: Option<u64>,
    ) -> Result<Value> {
        if self.inner.closed.load(Ordering::SeqCst) {
            bail!(
                self.inner
                    .closed_reason
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "ACP process closed".into())
            );
        }
        let eligible = method == "session/prompt"
            && self.inner.active.load(Ordering::SeqCst)
            && self.inner.state.lock().await.session.as_deref() == params["sessionId"].as_str();
        let goal = control
            .and_then(|control| control.goal.as_ref())
            .filter(|goal| {
                eligible && self.inner.goal_status.load(Ordering::SeqCst)
                    && params["sessionId"].as_str() == Some(goal.session.as_str())
            });
        struct GoalRequest<'a>(&'a Inner);
        impl Drop for GoalRequest<'_> {
            fn drop(&mut self) {
                self.0.goal_prompt.lock().unwrap().take();
            }
        }
        let _goal_request = goal.map(|_| GoalRequest(&self.inner));
        let clock = eligible.then(|| self.inner.permissions.lock().unwrap().clock.subscribe());
        let _permit = self
            .inner
            .requests
            .try_acquire()
            .context("ACP request queue full")?;
        let connection = self
            .inner
            .connection
            .get()
            .context("ACP SDK connection unavailable")?;
        let mut stopped = self.inner.stop.subscribe();
        struct PromptGeneration<'a>(&'a Inner, u64);
        impl Drop for PromptGeneration<'_> {
            fn drop(&mut self) {
                let mut queue = self.0.serial_followups.lock().unwrap();
                if queue.active_generation == Some(self.1) {
                    queue.active_generation = None;
                }
            }
        }
        let (response, _prompt_generation) = {
            // Admission and cancellation share this lock. Once handed to the
            // SDK a prompt has unknown effects and is never retried.
            let mut queue = self.inner.serial_followups.lock().unwrap();
            if steer_generation
                .is_some_and(|expected| !queue.accepting || queue.active_generation != Some(expected))
            {
                bail!("ACP correction target is no longer active");
            }
            if method == "session/prompt" && queue.enabled && !queue.accepting {
                bail!("ACP queued work discarded; prompt was not submitted");
            }
            let request = protocol_request(method, params)?;
            let response = crate::backend::PromptControl::dispatch(control, || {
                if let Some(goal) = goal {
                    *self.inner.goal_prompt.lock().unwrap() = Some(goal_status::Active {
                        session: goal.session.clone(),
                        status: goal.status.clone(),
                    });
                }
                connection.send_request(request).block_task()
            })?;
            let generation = if method == "session/prompt" && queue.enabled {
                queue.generation = queue.generation.wrapping_add(1);
                queue.active_generation = Some(queue.generation);
                Some(PromptGeneration(&self.inner, queue.generation))
            } else {
                None
            };
            (response, generation)
        };
        let operation = async {
            tokio::select! {
                biased;
                result = response => {
                    if let Some(goal) = goal {
                        let terminal = match &result {
                            Ok(value) => value["_meta"].get(goal_status::KEY),
                            Err(error) => error.data.as_ref().and_then(|data| data.get(goal_status::KEY)),
                        };
                        if let Some(value) = terminal {
                            goal.accept(value, true);
                        }
                    }
                    result.map_err(|error| {
                        if let Some(reason) = self.inner.closed_reason.lock().unwrap().clone() {
                            anyhow::Error::msg(reason)
                        } else if is_prompt_rate_limited(method, error.data.as_ref()) {
                            anyhow::Error::new(PromptRateLimited)
                        } else if matches!(method, "session/load" | "session/resume")
                            && error.code == crate::adapters::PI_SESSION_MISSING.into()
                        {
                            anyhow::Error::new(crate::adapters::PiSessionMissing)
                        } else {
                            anyhow::Error::from(error)
                        }
                    })
                },
                _ = stopped.changed() => Err(anyhow::anyhow!(self.inner.closed_reason.lock().unwrap().clone().unwrap_or_else(|| "ACP process closed".into()))),
            }
        };
        if method == "session/prompt" {
            operation.await
        } else {
            RequestDeadline::new(self.inner.options.timeout, clock)
                .wait(operation)
                .await
                .context("ACP request timed out")?
        }
    }
    pub async fn prompt(&self, text: &str, images: Vec<Value>) -> Result<Response> {
        self.prompt_controlled(text, images, None).await
    }
    pub(crate) async fn prompt_controlled(
        &self,
        text: &str,
        images: Vec<Value>,
        control: Option<&crate::backend::PromptControl>,
    ) -> Result<Response> {
        if self.inner.active.swap(true, Ordering::SeqCst) {
            bail!("An ACP response collector is already active");
        }
        struct ActiveGuard(Arc<Inner>);
        impl Drop for ActiveGuard {
            fn drop(&mut self) {
                self.0.serial_followups.lock().unwrap().discard();
                self.0.permissions.lock().unwrap().clear();
                self.0.active.store(false, Ordering::SeqCst);
            }
        }
        let _guard = ActiveGuard(self.inner.clone());
        self.inner.serial_followups.lock().unwrap().accepting = true;
        {
            let mut state = self.inner.state.lock().await;
            state.stop_reason = None;
            state.collected_text.clear();
            state.text_boundary_pending = false;
            state.collector_error = None;
            state.output = Output::default();
        }
        if self.session_id().await.is_none() {
            self.new_session().await?;
        }
        let session = self.session_id().await.unwrap();
        let mut content = vec![json!({"type":"text","text":text})];
        content.extend(images);
        let mut result = self
            .request_controlled(
                "session/prompt",
                json!({"sessionId":session,"prompt":content}),
                control,
                None,
            )
            .await;
        if self.queues_followups() {
            loop {
                if let Some(error) = self.inner.state.lock().await.collector_error.clone() {
                    result = Err(anyhow::anyhow!(error));
                }
                let next = {
                    let mut queue = self.inner.serial_followups.lock().unwrap();
                    if !queue.accepting
                        || !matches!(&result, Ok(value) if value["stopReason"] == "end_turn")
                        || self.inner.closed.load(Ordering::SeqCst)
                    {
                        queue.discard();
                        None
                    } else {
                        let next = queue.pending.pop_front();
                        if next.is_none() {
                            queue.accepting = false;
                        }
                        next
                    }
                };
                let Some(text) = next else { break };
                self.inner.state.lock().await.text_boundary_pending = true;
                result = self
                    .request(
                        "session/prompt",
                        json!({"sessionId":session,"prompt":[{"type":"text","text":text}]}),
                    )
                    .await;
            }
        }
        if self.inner.followups.load(Ordering::SeqCst) == 0 || result.is_err() {
            self.inner.permissions.lock().unwrap().clear();
        }
        if let Ok(result) = &result {
            let mut state = self.inner.state.lock().await;
            if state.stop_reason.is_none() {
                state.stop_reason = result["stopReason"].as_str().map(str::to_owned);
            }
        }
        if result.is_ok() {
            for delay in [10, 50, 200] {
                if !self.inner.state.lock().await.collected_text.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }
        // Follow-ups are part of the same coding turn. Keep one collector and
        // busy owner until each request settles (including transport failure).
        loop {
            let state = self.inner.state.lock().await;
            if self.inner.followups.load(Ordering::SeqCst) == 0 {
                if !self.queues_followups() {
                    self.inner.active.store(false, Ordering::SeqCst);
                }
                break;
            }
            drop(state);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        result?;
        let mut state = self.inner.state.lock().await;
        state.output.collector_closed = true;
        if let Some(error) = state.collector_error.take() {
            bail!(error);
        }
        let response = Response {
            text: std::mem::take(&mut state.collected_text),
            stop_reason: state.stop_reason.clone(),
            output: state.output.clone(),
        };
        drop(state);
        if let Some(control) = control {
            control.recorder()(&response.text, response.stop_reason.as_deref());
        }
        Ok(response)
    }
    pub async fn forward(&self, text: &str) -> Result<()> {
        {
            let mut queue = self.inner.serial_followups.lock().unwrap();
            if queue.enabled {
                if !queue.accepting
                    || !self.inner.active.load(Ordering::SeqCst)
                    || self.inner.closed.load(Ordering::SeqCst)
                {
                    bail!("No active ACP prompt accepting queued work");
                }
                if queue.pending.len() >= 8 {
                    bail!("ACP follow-up queue full");
                }
                queue.pending.push_back(text.into());
                return Ok(());
            }
        }
        let state = self.inner.state.lock().await;
        if !self.accepts_followups() {
            bail!("No active ACP prompt");
        }
        if self.inner.followups.load(Ordering::SeqCst) >= 8 {
            bail!("ACP follow-up queue full");
        }
        self.inner.followups.fetch_add(1, Ordering::SeqCst);
        drop(state);
        struct FollowupGuard(Arc<Inner>);
        impl Drop for FollowupGuard {
            fn drop(&mut self) {
                self.0.followups.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let _guard = FollowupGuard(self.inner.clone());
        let session = self.session_id().await.context("No active ACP session")?;
        let result = self
            .request(
                "session/prompt",
                json!({"sessionId":session,"prompt":[{"type":"text","text":text}]}),
            )
            .await;
        let result = result?;
        if let Some(reason) = result["stopReason"]
            .as_str()
            .filter(|reason| !reason.is_empty() && *reason != "end_turn")
        {
            self.inner.state.lock().await.stop_reason = Some(reason.into());
        }
        Ok(())
    }
    pub async fn cancel(&self) -> Result<()> {
        self.request_cancellation().await?;
        self.inner.state.lock().await.stop_reason = Some("cancelled".into());
        Ok(())
    }

    /// A written notification is not a backend stop response.
    pub(crate) async fn request_cancellation(&self) -> Result<()> {
        self.inner.serial_followups.lock().unwrap().discard();
        let _gate = self.inner.cancel_gate.lock().await;
        self.inner.permissions.lock().unwrap().clear();
        if self.inner.closed.load(Ordering::SeqCst) {
            bail!(
                self.inner
                    .closed_reason
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "ACP process closed".into())
            );
        }
        let (done, receipt) = oneshot::channel();
        {
            let mut writes = self.inner.cancel_writes.lock().unwrap();
            if writes.len() >= 128 {
                bail!("ACP cancellation queue full");
            }
            writes.push_back(done);
        }
        let sent = self
            .inner
            .connection
            .get()
            .context("ACP SDK connection unavailable")?
            .send_notification(UntypedMessage::new(
                "session/cancel",
                json!({"sessionId":self.session_id().await}),
            )?);
        if let Err(error) = sent {
            self.inner.cancel_writes.lock().unwrap().pop_back();
            return Err(error.into());
        }
        let result = tokio::time::timeout(self.inner.options.timeout, receipt).await;
        // Abandoned receipts stay in FIFO order until their notification is
        // written; subsequent cancellation waits for its own physical write.
        result
            .context("ACP cancellation write timed out")?
            .context("ACP cancellation write closed")?
            .map_err(anyhow::Error::msg)
    }

}

// Validate and serialize standard requests with the SDK schema. Responses stay
// in the bridge's JSON projection so advertised backend extensions survive.
fn protocol_request(method: &str, params: Value) -> Result<UntypedMessage> {
    use agent_client_protocol::schema::v1;
    macro_rules! typed {
        ($request:ty) => {{
            let request: $request = serde_json::from_value(params)?;
            request.to_untyped_message().map_err(Into::into)
        }};
    }
    match method {
        "initialize" => typed!(v1::InitializeRequest),
        "session/new" => typed!(v1::NewSessionRequest),
        "session/load" => typed!(v1::LoadSessionRequest),
        "session/resume" => typed!(v1::ResumeSessionRequest),
        "session/list" => typed!(v1::ListSessionsRequest),
        "session/prompt" => typed!(v1::PromptRequest),
        "session/set_mode" => typed!(v1::SetSessionModeRequest),
        "session/set_config_option" => typed!(v1::SetSessionConfigOptionRequest),
        "session/close" => typed!(v1::CloseSessionRequest),
        "session/delete" => typed!(v1::DeleteSessionRequest),
        _ => UntypedMessage::new(method, params).map_err(Into::into),
    }
}

fn choice_contains(options: &Value, value: &str) -> bool {
    options
        .as_array()
        .into_iter()
        .flatten()
        .any(|item| item["value"] == value || choice_contains(&item["options"], value))
}

impl Inner {
    async fn close(&self, message: &str) {
        self.serial_followups.lock().unwrap().discard();
        if !self.closed.swap(true, Ordering::SeqCst) {
            *self.closed_reason.lock().unwrap() = Some(message.into());
        }
        self.stop.send_replace(true);
        self.permissions.lock().unwrap().clear();
        self.permission_writes.lock().unwrap().clear();
        self.cancel_writes.lock().unwrap().clear();
    }
    async fn handle_update(self: &Arc<Self>, message: Value) {
        if message["method"] == goal_status::METHOD {
            if let Some(goal) = self.goal_prompt.lock().unwrap().as_ref() {
                goal.accept(&message["params"], false);
            }
            return;
        }
        if let Some(method) = message["method"].as_str()
            && method == "session/update"
        {
            let params = &message["params"];
            let session = params["sessionId"].as_str().unwrap_or("");
            let mut update = params["update"].clone();
            if let Some(part) = params.get("part").or_else(|| update.get("part")).cloned() {
                update = json!({"sessionUpdate":"agent_message_chunk","content":part});
            }
            let mut state = self.state.lock().await;
            if update["sessionUpdate"] == "available_commands_update" {
                let commands = update["availableCommands"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if state.session.as_deref() == Some(session) {
                    state.commands = commands;
                } else if state.session.is_none() && state.early_commands.len() < 16 {
                    state.early_commands.insert(session.into(), commands);
                }
            }
            if state.session.as_deref() != Some(session) {
                return;
            }
            if let Some(history) = self.history.lock().unwrap().as_mut() {
                let bytes = update.to_string().len();
                if history.bytes + bytes > 8 * 1024 * 1024 || history.updates.len() >= 16_384 {
                    history.overflow = true;
                } else {
                    history.bytes += bytes;
                    history.updates.push(update.clone());
                }
            }
            if !self.active.load(Ordering::SeqCst)
                && matches!(
                    update["sessionUpdate"].as_str(),
                    Some(
                        "agent_message_chunk"
                            | "tool_call"
                            | "tool_call_update"
                            | "agent_thought_chunk"
                    )
                )
            {
                return;
            }
            if self.active.load(Ordering::SeqCst) {
                let tool_calls = state.output.tool_calls;
                collect_output(&mut state.output, &update, &self.options.cwd);
                // A new tool starts a separate agent text block. Late updates
                // for an existing tool must not split subsequent token chunks.
                if state.output.tool_calls > tool_calls && !state.collected_text.trim().is_empty() {
                    state.text_boundary_pending = true;
                }
            }
            update["collectorImageCount"] = state.output.images.len().into();
            if self.active.load(Ordering::SeqCst)
                && update["sessionUpdate"] == "agent_message_chunk"
                && update["content"]["type"] == "text"
                && let Some(chunk) = update["content"]["text"].as_str()
            {
                let resumed = state.text_boundary_pending
                    && chunk.chars().any(|character| !character.is_whitespace());
                let missing_breaks = if resumed {
                    let trailing = state
                        .collected_text
                        .chars()
                        .rev()
                        .take_while(|character| character.is_whitespace())
                        .filter(|character| *character == '\n')
                        .take(2)
                        .count();
                    let leading = chunk
                        .chars()
                        .take_while(|character| character.is_whitespace())
                        .filter(|character| *character == '\n')
                        .take(2)
                        .count();
                    2usize.saturating_sub(trailing + leading)
                } else {
                    0
                };
                if state.collected_text.len() + chunk.len() + missing_breaks > 2 * 1024 * 1024 {
                    state.collector_error = Some("ACP response exceeded limit".into());
                    state.output.output_lost = true;
                } else {
                    let presented = format!("{}{}", "\n".repeat(missing_breaks), chunk);
                    state.collected_text.push_str(&presented);
                    if resumed {
                        state.text_boundary_pending = false;
                    }
                    if missing_breaks > 0 {
                        // collect_output above counts only original source text.
                        // Subscribers receive the same presentation as the final reply.
                        update["content"]["text"] = Value::String(presented);
                    }
                }
            }
            if update["sessionUpdate"] == "config_option_update" {
                let options = update["configOptions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                replace_config_options(&mut state, options);
            }
            if update["sessionUpdate"] == "current_mode_update" {
                state.modes["currentModeId"] = update["currentModeId"].clone();
            }
            drop(state);
            let _ = self.events.send(update);
        }
    }
    async fn permission_request(self: &Arc<Self>, params: Value, responder: Responder<Value>) {
        use crate::connectors::matrix_permissions::cancelled;
        let params = &params;
        let mut state = self.state.lock().await;
        let matching = self.active.load(Ordering::SeqCst)
            && !self.closed.load(Ordering::SeqCst)
            && state
                .session
                .as_deref()
                .is_some_and(|session| Some(session) == params["sessionId"].as_str());
        if matching {
            state.output.had_tool_activity = true;
        }
        drop(state);
        let key = serde_json::to_value(responder.id()).unwrap().to_string();
        let valid = crate::connectors::matrix_permissions::native_options(params).is_some()
            && params["toolCall"].is_object();
        let dispatch = {
            let mut permissions = self.permissions.lock().unwrap();
            if permissions.seen.contains(&key) {
                permissions.end_wait(&key);
                if let Some((current, cancel)) = permissions.pending.remove(&key) {
                    current.store(false, Ordering::SeqCst);
                    let _ = cancel.send(());
                }
                return;
            }
            let handler = permissions.handler.clone();
            if matching
                && valid
                && permissions.pending.len() < 32
                && permissions.seen.len() < 128
                && let Some(handler) = handler
            {
                permissions.seen.insert(key.clone());
                permissions.begin_wait(&key);
                let current = Arc::new(AtomicBool::new(true));
                let (cancel, cancelled) = oneshot::channel();
                permissions
                    .pending
                    .insert(key.clone(), (current.clone(), cancel));
                Some((handler, current, cancelled, permissions.generation))
            } else {
                None
            }
        };
        let Some((handler, current, cancel, generation)) = dispatch else {
            if matching {
                let _ = self.events.send(permission_notice(params));
            }
            let _ = responder.respond(json!({"outcome":cancelled()}));
            return;
        };
        let (reply, response) = oneshot::channel();
        let invocation = PermissionRequest {
            params: params.clone(),
            current: current.clone(),
            reply,
        };
        let delivered = handler.try_send(invocation).is_ok();
        let params = params.clone();
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let outcome = if delivered {
                tokio::select! { biased; _ = cancel => cancelled(), outcome = response => outcome.unwrap_or_else(|_| cancelled()) }
            } else {
                cancelled()
            };
            let Some(inner) = weak.upgrade() else {
                return;
            };
            {
                let mut permissions = inner.permissions.lock().unwrap();
                if permissions.generation == generation {
                    permissions.end_wait(&key);
                }
            }
            let write = inner
                .write_permission(&params, responder, outcome, current.clone(), generation)
                .await;
            {
                let mut permissions = inner.permissions.lock().unwrap();
                if permissions.generation == generation {
                    permissions.pending.remove(&key);
                }
                current.store(false, Ordering::SeqCst);
            }
            if write.is_err() {
                inner.close("ACP permission reply failed").await;
            }
        });
    }
    async fn write_permission(
        &self,
        params: &Value,
        responder: Responder<Value>,
        outcome: Value,
        current: Arc<AtomicBool>,
        generation: u64,
    ) -> Result<()> {
        use crate::connectors::matrix_permissions::cancelled;
        tokio::time::timeout(self.options.timeout, async {
            let valid = self.permissions.lock().unwrap().generation == generation
                && current.load(Ordering::SeqCst)
                && self.active.load(Ordering::SeqCst)
                && !self.closed.load(Ordering::SeqCst);
            let offered = outcome["outcome"] == "selected"
                && params["options"].as_array().is_some_and(|options| {
                    options.iter().any(|option| {
                        option["optionId"] == outcome["optionId"]
                            && (option["kind"] == "allow_once" || option["kind"] == "reject_once")
                    })
                });
            let outcome = if valid && offered {
                outcome
            } else {
                cancelled()
            };
            let key = serde_json::to_value(responder.id())?.to_string();
            let (done, receipt) = oneshot::channel();
            self.permission_writes.lock().unwrap().insert(
                key.clone(),
                PermissionWrite {
                    generation,
                    current,
                    done,
                },
            );
            let result = async {
                responder.respond(json!({"outcome":outcome}))?;
                receipt
                    .await
                    .context("ACP permission write closed")?
                    .map_err(anyhow::Error::msg)
            }
            .await;
            self.permission_writes.lock().unwrap().remove(&key);
            result
        })
        .await
        .context("ACP permission reply timed out")?
    }
}

fn permission_notice(params: &Value) -> Value {
    json!({"sessionUpdate":"permission_rejected","permission":"tool","path":null,"message":"Permission denied: approval unavailable for this request","sessionId":params["sessionId"]})
}

#[cfg(test)]
mod permission_tests;

#[cfg(all(test, unix))]
mod goal_tests;
