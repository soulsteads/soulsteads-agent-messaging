#[path = "support/threaded_reply.rs"]
mod threaded_reply;

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{
        FromRequest, Multipart, Request, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    response::{IntoResponse, Response},
    routing::{any, get},
};
use futures_util::StreamExt;
use serde_json::{Value, json};
use soulsteads_messaging::{config, connectors::http::Platform, runtime::Bridge};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    future::IntoFuture,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Mutex, Notify, watch},
    task::JoinHandle,
    time::timeout,
};

const ROOM: &str = "ROOM";
const ROOT: &str = "ROOT";
const SLACK_TEAM: &str = "TTEAM";
const SLACK_THREAD: &str = "1740000000.000001";
const TELEGRAM_CHAT: &str = "-100";
const TELEGRAM_TOPIC: i64 = 77;
const HELD_TEXT: &str = "wire replay terminal";

#[derive(Clone, Debug)]
struct RecordedRequest {
    ordinal: usize,
    method: String,
    path: String,
    body: Value,
}

#[derive(Clone)]
struct WireReplayFixture {
    kind: &'static str,
    verified_slack: bool,
    base: String,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    socket_inputs: Arc<Mutex<Vec<Value>>>,
    telegram_updates: Arc<Mutex<VecDeque<Value>>>,
    socket_updates: Arc<Mutex<VecDeque<Message>>>,
    discord_handshake_dispatches: Arc<Mutex<Option<tokio::sync::oneshot::Receiver<Vec<Value>>>>>,
    requests_changed: Arc<Notify>,
    socket_changed: Arc<Notify>,
    telegram_changed: Arc<Notify>,
    socket_ready: Arc<Notify>,
    socket_connected: Arc<AtomicBool>,
    unconfirmed_queue: Arc<AtomicBool>,
}

impl WireReplayFixture {
    fn new(kind: &'static str, base: String) -> Self {
        Self {
            kind,
            verified_slack: false,
            base,
            requests: Arc::default(),
            socket_inputs: Arc::default(),
            telegram_updates: Arc::default(),
            socket_updates: Arc::default(),
            discord_handshake_dispatches: Arc::default(),
            requests_changed: Arc::new(Notify::new()),
            socket_changed: Arc::new(Notify::new()),
            telegram_changed: Arc::new(Notify::new()),
            socket_ready: Arc::new(Notify::new()),
            socket_connected: Arc::new(AtomicBool::new(false)),
            unconfirmed_queue: Arc::default(),
        }
    }

    async fn record_socket(&self, value: Value) {
        self.socket_inputs.lock().await.push(value);
        self.socket_changed.notify_waiters();
    }

    async fn enqueue_telegram(&self, update: Value) {
        self.telegram_updates.lock().await.push_back(update);
        self.telegram_changed.notify_waiters();
    }

    async fn enqueue_socket(&self, event: Value) {
        self.enqueue_frame(Message::Text(event.to_string().into())).await;
    }

    async fn enqueue_frame(&self, frame: Message) {
        self.socket_updates.lock().await.push_back(frame);
        self.socket_changed.notify_waiters();
    }

    async fn next_telegram(&self) -> Vec<Value> {
        loop {
            let notified = self.telegram_changed.notified();
            if let Some(update) = self.telegram_updates.lock().await.pop_front() {
                return vec![update];
            }
            notified.await;
        }
    }

    async fn next_socket(&self) -> Message {
        loop {
            let notified = self.socket_changed.notified();
            if let Some(event) = self.socket_updates.lock().await.pop_front() {
                return event;
            }
            notified.await;
        }
    }

    async fn wait_for_socket(&self) -> Result<()> {
        let ready = timeout(Duration::from_secs(5), async {
            loop {
                let notified = self.socket_ready.notified();
                if self.socket_connected.load(Ordering::SeqCst) {
                    return;
                }
                notified.await;
            }
        })
        .await;
        if ready.is_err() {
            anyhow::bail!(
                "socket connection did not reach ingress readiness; HTTP replay: {:?}",
                self.requests().await
            );
        }
        Ok(())
    }

    async fn wait_for_request<F>(&self, name: &str, predicate: F) -> Result<RecordedRequest>
    where
        F: Fn(&RecordedRequest) -> bool,
    {
        let matched = timeout(Duration::from_secs(5), async {
            loop {
                let notified = self.requests_changed.notified();
                if let Some(request) = self
                    .requests
                    .lock()
                    .await
                    .iter()
                    .find(|request| predicate(request))
                    .cloned()
                {
                    return request;
                }
                notified.await;
            }
        })
        .await;
        match matched {
            Ok(request) => Ok(request),
            Err(_) => anyhow::bail!(
                "timed out waiting for {name}; HTTP replay: {:?}",
                self.requests().await
            ),
        }
    }

    async fn wait_for_socket_input<F>(&self, name: &str, predicate: F) -> Result<Value>
    where
        F: Fn(&Value) -> bool,
    {
        self.wait_for_socket_input_after(name, 0, predicate).await
    }

    async fn wait_for_socket_input_after<F>(&self, name: &str, start: usize, predicate: F) -> Result<Value>
    where
        F: Fn(&Value) -> bool,
    {
        timeout(Duration::from_secs(5), async {
            loop {
                let notified = self.socket_changed.notified();
                if let Some(value) = self
                    .socket_inputs
                    .lock()
                    .await
                    .iter()
                    .skip(start)
                    .find(|value| predicate(value))
                    .cloned()
                {
                    return value;
                }
                notified.await;
            }
        })
        .await
        .with_context(|| format!("timed out waiting for {name}"))
    }

    async fn requests(&self) -> Vec<RecordedRequest> {
        self.requests.lock().await.clone()
    }
}

async fn endpoint(State(fixture): State<WireReplayFixture>, request: Request) -> Response {
    let method = request.method().to_string();
    let path = request.uri().path().to_owned();
    let body = if fixture.kind == "discord"
        && request
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("multipart/form-data;"))
    {
        let mut body = json!({"multipart": {}});
        let mut parts = Multipart::from_request(request, &fixture).await.unwrap();
        while let Some(field) = parts.next_field().await.unwrap() {
            match field.name() {
                Some("payload_json") => {
                    body["multipart"]["payload_json"] =
                        serde_json::from_str(&field.text().await.unwrap()).unwrap();
                }
                Some("files[0]") => {
                    let name = field.file_name().unwrap().to_owned();
                    body["multipart"]["file"] =
                        json!({"name": name, "bytes": field.bytes().await.unwrap().as_ref()});
                }
                _ => panic!("unexpected Discord multipart field: {:?}", field.name()),
            }
        }
        body
    } else {
        let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    let ordinal = {
        let mut requests = fixture.requests.lock().await;
        let ordinal = requests.len() + 1;
        requests.push(RecordedRequest {
            ordinal,
            method,
            path: path.clone(),
            body: body.clone(),
        });
        ordinal
    };
    fixture.requests_changed.notify_waiters();
    if fixture.kind == "telegram" && path.ends_with("sendMessage")
        && body["text"].as_str().is_some_and(|text| text.starts_with("Context handoff to codex queued"))
        && fixture.unconfirmed_queue.swap(false, Ordering::SeqCst)
    {
        return axum::http::StatusCode::NO_CONTENT.into_response();
    }

    let response = if path.ends_with("getUpdates") {
        json!(fixture.next_telegram().await)
    } else if path.ends_with("getMe") {
        json!({"id": "BOT", "username": "bridge"})
    } else if path.ends_with("deleteWebhook") {
        json!(true)
    } else if path.ends_with("getFile") {
        json!({"file_path":"handoff-fixture.txt"})
    } else if path.ends_with("users/me") || path.ends_with("users/@me") {
        json!({"id": "BOT", "username": "bridge"})
    } else if path.ends_with("auth.test") {
        json!({"ok": true, "user_id": "UBOT", "team_id": SLACK_TEAM, "bot_id":"BFIXTURE"})
    } else if path.ends_with("bots.info") {
        json!({"ok":true,"bot":{"id":"BFIXTURE","app_id":"AFIXTURE"}})
    } else if path.ends_with("apps.connections.open") {
        json!({"ok": true, "url": fixture.base.replacen("http:", "ws:", 1) + "/socket"})
    } else if path.ends_with("gateway/bot") {
        json!({"url": fixture.base.replacen("http:", "ws:", 1) + "/socket"})
    } else if path.ends_with("chat.postEphemeral") {
        json!({"ok": true, "message_ts": format!("1740000003.{ordinal:06}")})
    } else if path.contains("chat.") {
        json!({"ok": true, "ts": "1740000002.000001"})
    } else {
        json!({"id": "17", "message_id": 17, "ok": true})
    };
    if fixture.kind == "telegram" && path.contains("/bot") {
        Json(json!({"ok": true, "result": response})).into_response()
    } else {
        Json(response).into_response()
    }
}

async fn upgrade(State(fixture): State<WireReplayFixture>, socket: WebSocketUpgrade) -> Response {
    socket
        .on_upgrade(move |socket| socket_conversation(socket, fixture))
        .into_response()
}

async fn socket_conversation(mut socket: WebSocket, fixture: WireReplayFixture) {
    let kind = fixture.kind;

    if kind == "discord" {
        socket
            .send(Message::Text(
                json!({"op": 10, "d": {"heartbeat_interval": 60_000}})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let mut resume_from = None;
        if let Some(Ok(message)) = socket.next().await
            && let Ok(text) = message.to_text()
            && let Ok(value) = serde_json::from_str::<Value>(text)
        {
            if value["op"] == 6 {
                resume_from = Some(value["d"]["seq"].as_u64().expect("resume sequence"));
            }
            fixture.record_socket(value).await;
        }
        let mut sequence = resume_from.unwrap_or(0);
        let pending = fixture.discord_handshake_dispatches.lock().await.take();
        if let Some(pending) = pending {
            let Ok(events) = pending.await else { return };
            for mut event in events {
                sequence += 1;
                event["s"] = json!(sequence);
                if socket.send(Message::Text(event.to_string().into())).await.is_err() {
                    return;
                }
            }
        }
        let session = format!("wire-replay-{}", fixture.socket_inputs.lock().await.len());
        socket
            .send(Message::Text(
                json!({"op": 0, "t": if resume_from.is_some() { "RESUMED" } else { "READY" }, "s": sequence + 1, "d": {
                    "session_id": session, "user":{"id":"BOT"}, "application":{"id":"70001"}
                }})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
    } else if kind == "slack" && fixture.verified_slack {
        let hello = json!({"type":"hello","connection_info":{"app_id":"AFIXTURE"}});
        if socket
            .send(Message::Text(hello.to_string().into()))
            .await
            .is_err()
        {
            return;
        }
    } else if kind == "mattermost"
        && let Some(Ok(message)) = socket.next().await
        && let Ok(text) = message.to_text()
        && let Ok(value) = serde_json::from_str(text)
    {
        fixture.record_socket(value).await;
    }

    fixture.socket_connected.store(true, Ordering::SeqCst);
    fixture.socket_ready.notify_waiters();
    loop {
        tokio::select! {
            frame = fixture.next_socket() => {
                let closes = matches!(frame, Message::Close(_));
                if socket.send(frame).await.is_err() || closes {
                    return;
                }
            }
            message = socket.next() => {
                let Some(Ok(message)) = message else { return; };
                if let Ok(text) = message.to_text()
                    && let Ok(value) = serde_json::from_str(text)
                {
                    fixture.record_socket(value).await;
                }
            }
        }
    }
}

struct ProtocolCase {
    kind: &'static str,
    wire: fn(&str, u64) -> Value,
    terminal_path: &'static str,
    activity_path: &'static str,
    typing_path: Option<&'static str>,
    verified_slack: bool,
}

#[path = "connectors/discord_native_help.rs"]
mod discord_native_help;
#[path = "connectors/slack_native_help.rs"]
mod slack_native_help;

const PROTOCOLS: [ProtocolCase; 4] = [
    ProtocolCase {
        kind: "telegram",
        wire: telegram_wire,
        terminal_path: "sendMessage",
        activity_path: "sendMessage",
        typing_path: Some("sendChatAction"),
        verified_slack: false,
    },
    ProtocolCase {
        kind: "mattermost",
        wire: mattermost_wire,
        terminal_path: "/api/v4/posts",
        activity_path: "/api/v4/posts",
        typing_path: None,
        verified_slack: false,
    },
    ProtocolCase {
        kind: "slack",
        wire: slack_wire,
        terminal_path: "chat.postMessage",
        activity_path: "chat.postMessage",
        typing_path: None,
        verified_slack: false,
    },
    ProtocolCase {
        kind: "discord",
        wire: discord_wire,
        terminal_path: "/messages",
        activity_path: "/messages",
        typing_path: Some("/typing"),
        verified_slack: false,
    },
];

fn telegram_wire(command: &str, id: u64) -> Value {
    json!({
        "update_id": id,
        "message": {
            "message_id": id,
            "chat": {"id": -100, "type": "supergroup"},
            "from": {"id": "human"},
            "is_topic_message": true,
            "message_thread_id": TELEGRAM_TOPIC,
            "text": format!("!oc {command}"),
        }
    })
}

fn mattermost_wire(command: &str, id: u64) -> Value {
    json!({
        "event": "posted",
        "data": {
            "post": json!({
                "id": format!("mattermost-{id}"),
                "channel_id": ROOM,
                "user_id": "human",
                "root_id": ROOT,
                "message": format!("!oc {command}"),
            }).to_string(),
            "channel_type": "O",
        }
    })
}

fn slack_wire(command: &str, id: u64) -> Value {
    json!({
        "type": "events_api",
        "envelope_id": format!("slack-envelope-{id}"),
        "payload": {
            "type": "event_callback",
            "team_id": SLACK_TEAM,
            "event": {
                "type": "app_mention",
                "channel": ROOM,
                "user": "human",
                "text": format!("<@UBOT> {command}"),
                "ts": format!("1740000001.{id:06}"),
                "thread_ts": SLACK_THREAD,
            }
        }
    })
}

fn discord_wire(command: &str, id: u64) -> Value {
    json!({
        "op": 0,
        "t": "MESSAGE_CREATE",
        "s": id,
        "d": {
            "id": format!("discord-{id}"),
            "channel_id": ROOM,
            "guild_id": "GUILD",
            "author": {"id": "human", "bot": false},
            "content": format!("<@BOT> {command}"),
        }
    })
}

fn assert_protocol_closure() {
    let names = PROTOCOLS
        .iter()
        .map(|case| case.kind)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        names,
        BTreeSet::from(["telegram", "mattermost", "slack", "discord"])
    );
    assert_eq!(
        PROTOCOLS.len(),
        names.len(),
        "each protocol must have one case"
    );
}

fn output_text<'a>(case: &ProtocolCase, request: &'a RecordedRequest) -> Option<&'a str> {
    match case.kind {
        "telegram" => request.body["text"].as_str(),
        "mattermost" => request.body["message"].as_str(),
        "slack" => request.body["text"].as_str(),
        "discord" => request.body["content"].as_str(),
        _ => None,
    }
}

fn is_output(case: &ProtocolCase, request: &RecordedRequest) -> bool {
    request.path.ends_with(case.terminal_path)
}

fn assert_routing(case: &ProtocolCase, request: &RecordedRequest, id: u64) -> Result<()> {
    ensure!(
        request.method == "POST",
        "{} output was not POST: {request:?}",
        case.kind
    );
    match case.kind {
        "telegram" => {
            ensure!(request.path.ends_with("sendMessage"), "{request:?}");
            ensure!(request.body["chat_id"] == TELEGRAM_CHAT, "{request:?}");
            ensure!(
                request.body["message_thread_id"] == TELEGRAM_TOPIC,
                "{request:?}"
            );
        }
        "mattermost" => {
            ensure!(request.path.ends_with("/api/v4/posts"), "{request:?}");
            ensure!(request.body["channel_id"] == ROOM, "{request:?}");
            ensure!(request.body["root_id"] == ROOT, "{request:?}");
        }
        "slack" => {
            ensure!(request.path.ends_with("chat.postMessage"), "{request:?}");
            ensure!(request.body["channel"] == ROOM, "{request:?}");
            ensure!(request.body["thread_ts"] == SLACK_THREAD, "{request:?}");
        }
        "discord" => {
            ensure!(request.path.ends_with("/messages"), "{request:?}");
            ensure!(request.body["content"].is_string(), "{request:?}");
            ensure!(
                request.body["message_reference"]["message_id"] == format!("discord-{id}"),
                "{request:?}"
            );
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn is_tool_activity(case: &ProtocolCase, request: &RecordedRequest) -> bool {
    if request.method != "POST" || !request.path.ends_with(case.activity_path) {
        return false;
    }
    if case.kind == "discord" {
        return request.path.ends_with(case.activity_path)
            && output_text(case, request) == Some(r"📖 Reading wire\.md — running");
    }
    if case.kind == "telegram" {
        return request.path.ends_with(case.activity_path)
            && output_text(case, request) == Some("📖 Reading wire.md — running")
            && request.body["entities"]
                .as_array()
                .is_none_or(Vec::is_empty);
    }
    if case.kind == "slack" {
        let block = &request.body["blocks"][0];
        let title = &block["elements"][0]["elements"][0];
        return request.path.ends_with(case.activity_path)
            && block["type"] == "rich_text"
            && title["type"] == "text"
            && title["style"]["bold"] != true
            && title["text"] == "📖 Reading wire.md — running";
    }
    let expected = if case.kind == "mattermost" {
        r"📖 Reading wire\.md — running"
    } else {
        "> 📖 Reading"
    };
    request.path.ends_with(case.activity_path) && output_text(case, request) == Some(expected)
}

fn assert_activity_routing(
    case: &ProtocolCase,
    request: &RecordedRequest,
    message_id: u64,
) -> Result<()> {
    ensure!(
        request.method == "POST",
        "{} activity was not POST: {request:?}",
        case.kind
    );
    match case.kind {
        "telegram" => {
            ensure!(request.path.ends_with("sendMessage"), "{request:?}");
            ensure!(request.body["chat_id"] == TELEGRAM_CHAT, "{request:?}");
            ensure!(
                request.body["message_thread_id"] == TELEGRAM_TOPIC,
                "{request:?}"
            );
        }
        "mattermost" => {
            ensure!(request.path.ends_with("/api/v4/posts"), "{request:?}");
            ensure!(
                request.body["channel_id"] == ROOM && request.body["root_id"] == ROOT,
                "{request:?}"
            );
        }
        "slack" => {
            ensure!(request.path.ends_with("chat.postMessage"), "{request:?}");
            ensure!(
                request.body["channel"] == ROOM && request.body["thread_ts"] == SLACK_THREAD,
                "{request:?}"
            );
        }
        "discord" => {
            ensure!(
                request.path == format!("/api/v10/channels/{ROOM}/messages"),
                "{request:?}"
            );
            ensure!(request.body["content"].is_string(), "{request:?}");
            ensure!(
                request.body["message_reference"]["message_id"] == format!("discord-{message_id}")
                    && request.body["allowed_mentions"]["replied_user"] == false,
                "{request:?}"
            );
        }
        _ => unreachable!(),
    }
    Ok(())
}

fn rpc_audit(path: &Path, permit_absent: bool) -> Result<Vec<Value>> {
    let input = match std::fs::read_to_string(path) {
        Ok(input) => input,
        Err(error) if permit_absent && error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(vec![]);
        }
        Err(error) => {
            return Err(error).with_context(|| format!("read ACP audit {}", path.display()));
        }
    };
    input
        .lines()
        .enumerate()
        .map(|(index, line)| {
            serde_json::from_str(line)
                .with_context(|| format!("parse ACP audit {} line {}", path.display(), index + 1))
        })
        .collect()
}

async fn wait_for_file(path: &Path, name: &str) -> Result<()> {
    timeout(Duration::from_secs(5), async {
        while !path.is_file() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .with_context(|| format!("timed out waiting for {name}"))
}

async fn wait_for_audit_method(path: &Path, method: &str) -> Result<()> {
    timeout(Duration::from_secs(5), async {
        loop {
            if rpc_audit(path, true)
                .is_ok_and(|rows| rows.iter().any(|row| row["method"] == method))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .with_context(|| format!("timed out waiting for ACP {method} in audit"))
}

struct RunningReplay {
    fixture: WireReplayFixture,
    bridge: Arc<Bridge>,
    shutdown: watch::Sender<bool>,
    platform: JoinHandle<anyhow::Result<()>>,
    server: JoinHandle<()>,
    release_file: Option<PathBuf>,
    cleaned: bool,
}

impl RunningReplay {
    async fn start(case: &ProtocolCase, held: bool) -> Result<(Self, tempfile::TempDir)> {
        Self::start_with_fixture(case, held, false, None, None, false).await
    }

    async fn start_with_controls(
        case: &ProtocolCase,
        config_options: Value,
    ) -> Result<(Self, tempfile::TempDir)> {
        Self::start_with_fixture(case, false, false, Some(config_options), None, false).await
    }

    async fn start_with_cancellable_hold(case: &ProtocolCase) -> Result<(Self, tempfile::TempDir)> {
        Self::start_with_fixture(case, true, true, None, None, false).await
    }

    async fn start_with_fixture(
        case: &ProtocolCase,
        held: bool,
        cancellable_hold: bool,
        config_options: Option<Value>,
        connector_settings: Option<(Value, u64)>,
        command_preview: bool,
    ) -> Result<(Self, tempfile::TempDir)> {
        Self::start_with_backend(
            case,
            held,
            cancellable_hold,
            config_options,
            connector_settings,
            false,
            command_preview,
        )
        .await
    }

    async fn start_with_backend(
        case: &ProtocolCase,
        held: bool,
        cancellable_hold: bool,
        config_options: Option<Value>,
        connector_settings: Option<(Value, u64)>,
        native_backend: bool,
        command_preview: bool,
    ) -> Result<(Self, tempfile::TempDir)> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let mut fixture = WireReplayFixture::new(case.kind, base.clone());
        fixture.verified_slack = case.verified_slack;
        let root = tempfile::tempdir()?;
        let audit = root.path().join("rpc-audit.jsonl");
        let started = root.path().join("prompt-started");
        let release = root.path().join("prompt-release");
        let mut acp_env = BTreeMap::from([(
            "ACP_FIXTURE_RPC_AUDIT".to_owned(),
            audit.to_string_lossy().to_string(),
        )]);
        if let Some(config_options) = config_options {
            acp_env.insert(
                "ACP_FIXTURE_CONFIG_OPTIONS".to_owned(),
                config_options.to_string(),
            );
        }
        if held {
            let script = root.path().join("held-script.json");
            let action = if cancellable_hold {
                json!({
                    "updates": [
                        {"update": {"sessionUpdate": "tool_call", "toolCallId": "wire-read", "title": "read", "status": "in_progress", "rawInput": {"filePath": "wire.md"}}},
                        {"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": HELD_TEXT}}},
                    ],
                    "hold": true,
                })
            } else {
                json!({
                    "updates": [
                        {"update": {"sessionUpdate": "tool_call", "toolCallId": "wire-read", "title": "read", "status": "in_progress", "rawInput": {"filePath": "wire.md"}}},
                        {"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": HELD_TEXT}}},
                    ],
                    "startedFile": started,
                    "releaseFile": release,
                    "stopReason": "end_turn",
                })
            };
            std::fs::write(&script, json!([action]).to_string())?;
            acp_env.insert(
                "ACP_FIXTURE_MATRIX_SCRIPT".to_owned(),
                script.to_string_lossy().to_string(),
            );
            acp_env.insert(
                "ACP_FIXTURE_MATRIX_COUNTER".to_owned(),
                root.path()
                    .join("script-counter")
                    .to_string_lossy()
                    .to_string(),
            );
        }
        let mut settings = json!({
            "rateLimitSeconds": 0,
            "sessionStorePath": root.path().join("store.json"),
            "mattermost": {"allowedChannels": [ROOM]},
            "acp": {
                "command": env!("CARGO_BIN_EXE_acp-fixture"),
                "agentHome": root.path(),
                "args": [],
                "env": acp_env,
            },
        });
        if command_preview {
            settings["toolMessages"] = json!({"showCommandPreview":true});
        }
        if native_backend {
            settings["acp"] = json!({
                "transport":"native","command":"/usr/bin/python3",
                "args":["-B",concat!(env!("CARGO_MANIFEST_DIR"),"/tests/fixtures/native_api.py")],
                "agentHome":root.path(),
                "env":{"NATIVE_FIXTURE_ROOT":root.path(),"NATIVE_FIXTURE_MODEL_REFRESH":"1"}
            });
        }
        if let Some((connector, cooldown)) = connector_settings {
            if connector["backendContextHandoff"] == true {
                let script = root.path().join("carry-target.json");
                std::fs::write(&script, json!([{
                    "updates":[{"update":{"sessionUpdate":"agent_message_chunk",
                        "content":{"type":"text","text":"Target accepted the handoff"}}}],
                    "stopReason":"end_turn"
                }]).to_string())?;
                settings["acp"]["backends"]["codex"] = json!({
                    "command":env!("CARGO_BIN_EXE_acp-fixture"), "args":[], "transport":"acp",
                    "env":{"ACP_FIXTURE_RPC_AUDIT":root.path().join("carry-target.jsonl"),
                        "ACP_FIXTURE_MATRIX_SCRIPT":script,
                        "ACP_FIXTURE_MATRIX_COUNTER":root.path().join("carry-target-counter")},
                });
            }
            settings[case.kind] = connector;
            settings["rateLimitSeconds"] = json!(cooldown);
        }
        let configuration = config::load(&settings.to_string(), &BTreeMap::new())?;
        let bridge = Arc::new(Bridge::new(
            configuration,
            BTreeMap::from([("SLACK_APP_TOKEN".to_owned(), "wire-app-token".to_owned())]),
            root.path().join("sessions"),
        )?);
        let server_fixture = fixture.clone();
        let server = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                Router::new()
                    .route("/socket", get(upgrade))
                    .route("/api/v4/websocket", get(upgrade))
                    .fallback(any(endpoint))
                    .with_state(server_fixture),
            )
            .into_future()
            .await;
        });
        let (shutdown, receiver) = watch::channel(false);
        let runtime_bridge = bridge.clone();
        let kind = case.kind;
        let verified_slack = case.verified_slack;
        let platform = tokio::spawn(async move {
            let platform = Platform::new(kind, &base, "wire-token", "", "");
            if verified_slack {
                platform
                    .identify_gateway_slack()
                    .await?
                    .run_slack_with_app_token(runtime_bridge, receiver, "wire-app-token".into())
                    .await
            } else {
                platform.run(runtime_bridge, receiver).await
            }
        });
        let running = Self {
            fixture,
            bridge,
            shutdown,
            platform,
            server,
            release_file: (held && !cancellable_hold).then_some(release),
            cleaned: false,
        };
        running.wait_ready(case).await?;
        Ok((running, root))
    }

    async fn wait_ready(&self, case: &ProtocolCase) -> Result<()> {
        if case.kind == "telegram" {
            self.fixture
                .wait_for_request("Telegram getUpdates", |request| {
                    request.path.ends_with("getUpdates")
                })
                .await?;
        } else {
            self.fixture.wait_for_socket().await?;
        }
        Ok(())
    }

    async fn dispatch(&self, case: &ProtocolCase, command: &str, id: u64) {
        let wire = (case.wire)(command, id);
        if case.kind == "telegram" {
            self.fixture.enqueue_telegram(wire).await;
        } else {
            self.fixture.enqueue_socket(wire).await;
        }
    }

    async fn cleanup(&mut self) -> Result<Vec<RecordedRequest>> {
        if let Some(release) = self.release_file.take() {
            let _ = std::fs::write(release, "cleanup release");
        }
        let _ = self.shutdown.send(true);
        let platform = match timeout(Duration::from_secs(3), &mut self.platform).await {
            Ok(result) => result
                .context("platform task panicked")
                .and_then(|result| result),
            Err(_) => {
                self.platform.abort();
                Err(anyhow::anyhow!("platform task did not stop"))
            }
        };
        let bridge = self.bridge.shutdown().await;
        let requests = self.fixture.requests().await;
        self.server.abort();
        self.cleaned = true;
        platform.and(bridge).map(|_| requests)
    }
}

impl Drop for RunningReplay {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        if let Some(release) = self.release_file.take() {
            let _ = std::fs::write(release, "drop release");
        }
        let _ = self.shutdown.send(true);
        self.platform.abort();
        self.server.abort();
        let bridge = self.bridge.clone();
        tokio::spawn(async move {
            let _ = bridge.shutdown().await;
        });
    }
}

async fn verify_wire_handoff(case: &ProtocolCase) -> Result<()> {
    let mut settings = json!({"allowedUsers":["human"], "threadIsolation":true,
        "backendContextHandoff":true});
    if case.kind == "mattermost" {
        settings["allowedChannels"] = json!([ROOM]);
    }
    let (mut running, root) =
        RunningReplay::start_with_fixture(case, false, false, None, Some((settings, 0)), false)
            .await?;
    let target = root.path().join("carry-target.jsonl");
    let store = root.path().join("store.json");
    let result = async {
        let step = |id, command, text| {
            let running = &running;
            async move {
                running.dispatch(case, command, id).await;
                let receipt = running
                    .fixture
                    .wait_for_request(text, |request| {
                        is_output(case, request)
                            && output_text(case, request).is_some_and(|body| body.contains(text))
                            && assert_routing(case, request, id).is_ok()
                    })
                    .await?;
                assert_routing(case, &receipt, id)
            }
        };
        step(101, "Record blue-juniper", "hello").await?;
        let baseline = std::fs::read(&store)?;
        let telegram_attachment = |caption, id| {
            let mut file = telegram_wire(caption, id);
            let message = file["message"].as_object_mut().unwrap();
            let caption = message.remove("text").unwrap();
            message.insert("caption".into(), caption);
            message.insert(
                "document".into(),
                json!({"file_id":"doc-fixture","file_name":"handoff-fixture.txt"}),
            );
            file
        };
        if case.kind == "telegram" {
            running.fixture.enqueue_telegram(telegram_attachment("/backend codex --carry", 102)).await;
            running.fixture.wait_for_request("attachment caption refusal", |req| {
                is_output(case, req) && output_text(case, req).is_some_and(|text| text.contains("as plain text without attachments"))
            }).await?;
            assert!(!target.exists());
            assert_eq!(std::fs::read(&store)?, baseline);
        }
        step(
            103,
            "/backend codex --carry",
            "Context handoff to codex queued",
        )
        .await?;
        ensure!(
            !target.exists() && std::fs::read(&store)? == baseline,
            "{} queue touched the target or changed the binding",
            case.kind
        );
        if case.kind == "telegram" {
            let after = running.fixture.requests().await.len();
            running.fixture.enqueue_telegram(telegram_attachment("Do not carry this attachment caption", 104)).await;
            let download = running.fixture.wait_for_request("download fixture", |req| {
                req.ordinal > after && req.method == "GET" && req.path.ends_with("/handoff-fixture.txt")
            }).await?;
            running.fixture.wait_for_request("source attachment reply", |req| {
                req.ordinal > download.ordinal && is_output(case, req)
                    && output_text(case, req).is_some_and(|text| text.contains("hello world"))
            }).await?;
            assert!(!target.exists(), "an attachment must not consume the queue");
        }
        step(105, "Continue from the marker", "Target accepted the handoff").await?;
        let event = Platform::new(case.kind, "http://127.0.0.1:9", "fixture", "UBOT", "bridge")
            .map(&(case.wire)("", 105)).context("map wire scope")?;
        assert_eq!(running.bridge.selected(case.kind, &running.bridge.context(&event))?, "codex");
        let calls: Vec<Value> = std::fs::read_to_string(&target)?.lines()
            .map(serde_json::from_str).collect::<Result<_,_>>()?;
        assert_eq!(
            calls
                .iter()
                .filter(|call| call["method"] == "session/new")
                .count(),
            1
        );
        assert!(!calls.iter().any(|call| matches!(
            call["method"].as_str(),
            Some("session/load" | "session/resume")
        )));
        let prompts: Vec<_> = calls
            .iter()
            .filter(|call| call["method"] == "session/prompt")
            .map(|call| &call["params"])
            .collect();
        assert_eq!(prompts.len(), 1);
        let text = prompts[0]["prompt"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("Record blue-juniper")
                && text.contains("hello")
                && text.ends_with("Continue from the marker"),
            "{text}"
        );
        assert!(!text.contains("Do not carry this attachment caption") && !text.contains("handoff-fixture.txt"));

        Ok::<_, anyhow::Error>(())
    }
    .await;
    let cleanup = running.cleanup().await;
    result.and(cleanup.map(|_| ()))
}

#[tokio::test]
async fn context_handoff_over_chat_wire() -> Result<()> {
    assert_protocol_closure();
    let results = futures_util::future::join_all(
        PROTOCOLS
            .iter()
            .map(|case| async { verify_wire_handoff(case).await.with_context(|| case.kind) }),
    )
    .await;
    let failures: Vec<_> = results
        .into_iter()
        .filter_map(Result::err)
        .map(|error| format!("{error:#}"))
        .collect();
    ensure!(failures.is_empty(), "{}", failures.join("\n"));
    Ok(())
}

#[tokio::test]
async fn telegram_unconfirmed_handoff_notice_does_not_arm_the_queue() -> Result<()> {
    let case = &PROTOCOLS[0];
    assert_eq!(case.kind, "telegram");
    let (mut running, root) = RunningReplay::start_with_fixture(case, false, false, None,
        Some((json!({"allowedUsers":["human"], "threadIsolation":true, "backendContextHandoff":true}), 0)), false).await?;
    let result = async {
        running.dispatch(case, "Keep this on the source", 201).await;
        running.fixture.wait_for_request("source reply", |req| output_text(case, req) == Some("hello world")).await?;
        running.fixture.unconfirmed_queue.store(true, Ordering::SeqCst);
        running.dispatch(case, "/backend codex --carry", 202).await;
        let warning = running.fixture.wait_for_request("unconfirmed queue warning", |req| {
            is_output(case, req) && output_text(case, req).is_some_and(|text| text.contains("could not be confirmed; no context handoff is queued"))
        }).await?;
        running.dispatch(case, "Stay with the source", 203).await;
        running.fixture.wait_for_request("next source reply", |req| req.ordinal > warning.ordinal
            && is_output(case, req) && output_text(case, req) == Some("hello world")).await?;
        assert!(!root.path().join("carry-target.jsonl").exists());
        assert_eq!(running.bridge.selected("telegram", "-100:77")?, "opencode");
        Ok::<_, anyhow::Error>(())
    }.await;
    let cleanup = running.cleanup().await;
    result.and(cleanup.map(|_| ()))
}

const COMMON_LOCAL_COMMANDS: &[(u64, &str, &str)] = &[
    (1, "/help", "Bridge commands:"),
    (2, "/h", "Bridge commands:"),
    (3, "/commands", "Bridge commands:"),
    (4, "/status", "No active session."),
    (5, "/clear", "No active session."),
    (6, "/reset", "No active session."),
    (7, "/d", "No active session."),
    (8, "/detach", "No active session."),
    (9, "/backend", "Backend: opencode"),
    (10, "/restart", "Restart is not enabled."),
];

#[tokio::test]
async fn chat_command_menu_fallback_works_on_threaded_socket_connectors() -> Result<()> {
    for case in PROTOCOLS.iter().filter(|case| case.kind != "telegram") {
        let (mut running, root) = RunningReplay::start(case, false).await?;
        let result: Result<()> = async {
            for (id, command, expected) in [
                (801, "!help", "Bridge commands:"),
                (802, "!status", "No active session."),
                (803, "!backend", "Backend: opencode"),
            ] {
                running.dispatch(case, command, id).await;
                let response = running.fixture.wait_for_request(command, |request| {
                    is_output(case, request)
                        && output_text(case, request).is_some_and(|text| text.contains(expected))
                }).await?;
                assert_routing(case, &response, id)?;
                if command == "!help" {
                    let text = output_text(case, &response).unwrap();
                    let (_, aliases) = text.split_once("Plain-text commands (address the bot as usual):\n")
                        .context("Greeting has no plain-text command section")?;
                    let names: Vec<_> = aliases.lines()
                        .take_while(|line| line.starts_with("- "))
                        .map(|line| line[2..].split(" - ").next().unwrap()).collect();
                    assert_eq!(names, ["!help", "!status", "!backend", "!bridge-config", "!model"], "{} menu lists non-alias commands", case.kind);
                }
            }
            Ok(())
        }.await;
        let requests = running.cleanup().await;
        result?;
        assert_eq!(requests?.iter().filter(|request| is_output(case, request)).count(), 3);
        assert!(rpc_audit(&root.path().join("rpc-audit.jsonl"), true)?.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn discord_file_caption_does_not_invoke_the_text_model_alias() -> Result<()> {
    discord_caption_remains_prompt("!model two").await
}

#[tokio::test]
async fn discord_file_caption_does_not_invoke_the_slash_model_control() -> Result<()> {
    discord_caption_remains_prompt("/model two").await
}

async fn discord_caption_remains_prompt(text: &str) -> Result<()> {
    let case = PROTOCOLS.iter().find(|case| case.kind == "discord").unwrap();
    let options = json!([{"id":"backend-model","category":"model","currentValue":"one","options":[{"value":"one"},{"value":"two"}]}]);
    let (mut running, root) = RunningReplay::start_with_controls(case, options).await?;
    let mut caption = discord_wire(text, 805);
    caption["d"]["attachments"] = json!([{
        "id":"900001", "filename":"fixture.txt", "size":5,
        "url":"https://attachment-fixture.invalid/fixture.txt"
    }]);
    running.fixture.enqueue_socket(caption).await;
    let response = running.fixture.wait_for_request("Discord caption outcome", |r| is_output(case, r)).await;
    let requests = running.cleanup().await?;
    let response = response?;
    assert_routing(case, &response, 805)?;
    let audit = rpc_audit(&root.path().join("rpc-audit.jsonl"), false)?;
    let prompts: Vec<_> = audit.iter().filter(|r| r["method"] == "session/prompt").collect();
    assert_eq!(prompts.len(), 1, "Discord caption did not reach the original prompt path: {audit:?}");
    assert_eq!(prompts[0]["params"]["prompt"][0]["text"], text);
    assert!(!audit.iter().any(|r| r["method"] == "session/set_config_option"));
    assert!(!requests.iter().any(|r| r.path.contains("fixture.txt")));
    Ok(())
}

async fn common_local_commands(case: &ProtocolCase) -> Result<()> {
    let (mut running, root) = RunningReplay::start(case, false).await?;
    let result: Result<()> = async {
        for &(id, command, expected) in COMMON_LOCAL_COMMANDS {
            let prior = running
                .fixture
                .requests()
                .await
                .last()
                .map(|request| request.ordinal)
                .unwrap_or(0);
            running.dispatch(case, command, id).await;
            let response = running
                .fixture
                .wait_for_request(command, |request| {
                    request.ordinal > prior
                        && is_output(case, request)
                        && output_text(case, request).is_some_and(|text| text.contains(expected))
                })
                .await?;
            assert_routing(case, &response, id)?;
        }

        if case.kind == "slack" {
            for id in 1..=COMMON_LOCAL_COMMANDS.len() as u64 {
                running
                    .fixture
                    .wait_for_socket_input("Slack envelope acknowledgement", |value| {
                        value["envelope_id"] == format!("slack-envelope-{id}")
                    })
                    .await?;
            }
        }
        match case.kind {
            "mattermost" => {
                let auth = running
                    .fixture
                    .wait_for_socket_input("Mattermost authentication challenge", |value| {
                        value["action"] == "authentication_challenge"
                    })
                    .await?;
                ensure!(auth["data"]["token"] == "wire-token", "{auth:?}");
            }
            "discord" => {
                let identify = running
                    .fixture
                    .wait_for_socket_input("Discord IDENTIFY", |value| value["op"] == 2)
                    .await?;
                ensure!(identify["d"]["token"] == "wire-token", "{identify:?}");
            }
            _ => {}
        }
        Ok(())
    }
    .await;
    let requests = running.cleanup().await;
    result?;
    let requests = requests?;
    ensure!(
        requests
            .iter()
            .filter(|request| is_output(case, request))
            .count()
            == COMMON_LOCAL_COMMANDS.len(),
        "local commands produced an unexpected outbound response count for {}: {requests:?}",
        case.kind
    );
    let methods = rpc_audit(&root.path().join("rpc-audit.jsonl"), true)?;
    ensure!(
        !methods
            .iter()
            .any(|request| request["method"] == "session/prompt"),
        "local commands unexpectedly generated an ACP prompt: {methods:?}"
    );
    ensure!(
        methods
            .iter()
            .filter(|request| request["method"] == "session/new")
            .count()
            == 1,
        "/restart must open exactly one ACP session without prompting: {methods:?}"
    );
    Ok(())
}

const CONTROL_COMMANDS: &[(u64, &str, &str)] = &[
    (21, "/model two", "\"currentValue\":\"two\""),
    (22, "/models", "\"id\":\"backend-model\""),
    (23, "/effort high", "\"currentValue\":\"high\""),
    (24, "/mode", "null"),
    (25, "/agent", "null"),
    (26, "/config backend-model one", "\"currentValue\":\"one\""),
];

async fn advertised_controls(case: &ProtocolCase) -> Result<()> {
    let options = json!([
        {"id":"backend-model","category":"model","currentValue":"one","options":[{"options":[{"value":"one"},{"value":"two"}]}]},
        {"id":"reasoning","category":"thought_level","currentValue":"low","options":[{"value":"low"},{"value":"high"}]}
    ]);
    let (mut running, root) = RunningReplay::start_with_controls(case, options).await?;
    let mut controls = CONTROL_COMMANDS.to_vec();
    if case.kind != "telegram" {
        controls.extend([
            (27, "!model two", "Current model:"),
            (28, "!model", "Current model:"),
        ]);
    }
    let result: Result<()> = async {
        for &(id, command, expected) in &controls {
            let expected = match (case.kind, command) {
                ("telegram", "/model two") => "Current model: two",
                ("slack" | "discord" | "mattermost", "/model two") => "Current model:",
                _ => expected,
            };
            let prior = running
                .fixture
                .requests()
                .await
                .last()
                .map(|request| request.ordinal)
                .unwrap_or(0);
            running.dispatch(case, command, id).await;
            let response = running
                .fixture
                .wait_for_request(command, |request| {
                    request.ordinal > prior
                        && is_output(case, request)
                        && output_text(case, request).is_some_and(|text| text.contains(expected))
                })
                .await?;
            assert_routing(case, &response, id)?;
            if matches!(command, "/model two" | "!model two" | "!model") {
                let reply = output_text(case, &response).context("Missing model reply")?;
                ensure!(reply.lines().next().is_some_and(|line| line.contains("two")), "{reply}");
                ensure!(!reply.contains("currentValue"), "{reply}");
            }
        }
        if case.kind == "slack" {
            for &(id, _, _) in &controls {
                running
                    .fixture
                    .wait_for_socket_input("Slack envelope acknowledgement", |value| {
                        value["envelope_id"] == format!("slack-envelope-{id}")
                    })
                    .await?;
            }
        }
        Ok(())
    }
    .await;
    let requests = running.cleanup().await;
    result?;
    let requests = requests?;
    ensure!(
        requests
            .iter()
            .filter(|request| is_output(case, request))
            .count()
            == controls.len(),
        "controls produced an unexpected outbound response count for {}: {requests:?}",
        case.kind
    );
    let methods = rpc_audit(&root.path().join("rpc-audit.jsonl"), false)?;
    ensure!(
        methods
            .iter()
            .filter(|request| request["method"] == "session/new")
            .count()
            == 1,
        "controls must share one opened ACP session: {methods:?}"
    );
    ensure!(
        !methods
            .iter()
            .any(|request| request["method"] == "session/prompt"),
        "controls unexpectedly generated an ACP prompt: {methods:?}"
    );
    Ok(())
}

const PICKER_DISABLED_COMMANDS: &[(u64, &str)] = &[
    (41, "/p"),
    (42, "/projects"),
    (43, "/s"),
    (44, "/sessions"),
    (45, "/r"),
    (46, "/reload"),
    (47, "/m"),
    (48, "/mirror"),
];

async fn picker_disabled_commands(case: &ProtocolCase) -> Result<()> {
    let (mut running, root) = RunningReplay::start(case, false).await?;
    let result: Result<()> = async {
        for &(id, command) in PICKER_DISABLED_COMMANDS {
            let prior = running
                .fixture
                .requests()
                .await
                .last()
                .map(|request| request.ordinal)
                .unwrap_or(0);
            running.dispatch(case, command, id).await;
            let expected = format!("Unknown command: {command}. Try /help");
            let response = running
                .fixture
                .wait_for_request(command, |request| {
                    request.ordinal > prior
                        && is_output(case, request)
                        && output_text(case, request).is_some_and(|text| text == expected)
                })
                .await?;
            assert_routing(case, &response, id)?;
        }
        if case.kind == "slack" {
            for &(id, _) in PICKER_DISABLED_COMMANDS {
                running
                    .fixture
                    .wait_for_socket_input("Slack envelope acknowledgement", |value| {
                        value["envelope_id"] == format!("slack-envelope-{id}")
                    })
                    .await?;
            }
        }
        Ok(())
    }
    .await;
    let requests = running.cleanup().await;
    result?;
    let requests = requests?;
    ensure!(
        requests
            .iter()
            .filter(|request| is_output(case, request))
            .count()
            == PICKER_DISABLED_COMMANDS.len(),
        "picker-disabled commands produced an unexpected outbound response count for {}: {requests:?}",
        case.kind
    );
    let methods = rpc_audit(&root.path().join("rpc-audit.jsonl"), true)?;
    ensure!(
        !methods.iter().any(|request| matches!(
            request["method"].as_str(),
            Some("session/new" | "session/prompt")
        )),
        "picker-disabled commands unexpectedly opened or prompted an ACP session: {methods:?}"
    );
    Ok(())
}

async fn held_turn_cancellation(case: &ProtocolCase) -> Result<()> {
    let (mut running, root) = RunningReplay::start_with_cancellable_hold(case).await?;
    let result: Result<()> = async {
        let prompt_id = 61;
        let cancel_id = 62;
        running.dispatch(case, "question", prompt_id).await;
        let activity = running
            .fixture
            .wait_for_request("held prompt activity", |request| {
                is_tool_activity(case, request)
            })
            .await?;
        assert_activity_routing(case, &activity, prompt_id)?;
        running.dispatch(case, "/cancel", cancel_id).await;
        let cancellation = running
            .fixture
            .wait_for_request("cancellation acknowledgement", |request| {
                request.ordinal > activity.ordinal
                    && is_output(case, request)
                    && output_text(case, request) == Some("Cancellation requested.")
            })
            .await?;
        assert_routing(case, &cancellation, cancel_id)?;
        if case.kind == "slack" {
            for id in [prompt_id, cancel_id] {
                running
                    .fixture
                    .wait_for_socket_input("Slack envelope acknowledgement", |value| {
                        value["envelope_id"] == format!("slack-envelope-{id}")
                    })
                    .await?;
            }
        }
        // The audit file exists from the first RPC; wait for the cancel itself
        // rather than the file, since the acknowledgement precedes forwarding.
        wait_for_audit_method(&root.path().join("rpc-audit.jsonl"), "session/cancel").await?;
        let methods = rpc_audit(&root.path().join("rpc-audit.jsonl"), false)?;
        ensure!(
            methods
                .iter()
                .filter(|request| request["method"] == "session/prompt")
                .count()
                == 1,
            "held ingress must issue one ACP prompt before cancellation: {methods:?}"
        );
        ensure!(
            methods
                .iter()
                .filter(|request| request["method"] == "session/cancel")
                .count()
                == 1,
            "real ingress cancellation did not reach ACP exactly once: {methods:?}"
        );
        Ok(())
    }
    .await;
    let requests = running.cleanup().await;
    result?;
    let requests = requests?;
    ensure!(
        requests
            .iter()
            .filter(|request| is_output(case, request))
            .count()
            == 2,
        "held cancellation produced an unexpected outbound response count for {}: {requests:?}",
        case.kind
    );
    ensure!(
        !requests.iter().any(|request| {
            is_output(case, request)
                && output_text(case, request).is_some_and(|text| text.contains(HELD_TEXT))
        }),
        "held fixture emitted terminal text after cancellation for {}: {requests:?}",
        case.kind
    );
    Ok(())
}

async fn held_tool_activity(case: &ProtocolCase) -> Result<()> {
    let (mut running, root) = RunningReplay::start(case, true).await?;
    let result: Result<()> = async {
        let id = 99;
        let prior = running
            .fixture
            .requests()
            .await
            .last()
            .map(|request| request.ordinal)
            .unwrap_or(0);
        running.dispatch(case, "question", id).await;
        wait_for_file(&root.path().join("prompt-started"), "held ACP prompt start").await?;
        let activity = running
            .fixture
            .wait_for_request("real tool activity", |request| {
                request.ordinal > prior && is_tool_activity(case, request)
            })
            .await?;
        assert_activity_routing(case, &activity, id)?;
        ensure!(
            running
                .fixture
                .requests()
                .await
                .iter()
                .filter(|request| {
                    request.ordinal >= activity.ordinal && is_tool_activity(case, request)
                })
                .count()
                == 1,
            "expected one activity before release for {}",
            case.kind
        );
        if let Some(typing_path) = case.typing_path {
            running
                .fixture
                .wait_for_request("platform typing", |request| {
                    request.ordinal > prior && request.path.ends_with(typing_path)
                })
                .await?;
        }
        let visible_before_release = running
            .fixture
            .requests()
            .await
            .into_iter()
            .filter(|request| is_output(case, request))
            .filter(|request| {
                output_text(case, request).is_some_and(|text| text.contains(HELD_TEXT))
            })
            .count();
        ensure!(
            visible_before_release == 0,
            "terminal text was sent before release for {}",
            case.kind
        );
        std::fs::write(root.path().join("prompt-release"), "release")?;
        let terminal = running
            .fixture
            .wait_for_request("terminal response", |request| {
                request.ordinal > activity.ordinal
                    && is_output(case, request)
                    && output_text(case, request).is_some_and(|text| text.contains(HELD_TEXT))
            })
            .await?;
        assert_routing(case, &terminal, id)?;
        Ok(())
    }
    .await;
    let requests = running.cleanup().await;
    result?;
    let requests = requests?;
    let terminal_count = requests
        .iter()
        .filter(|request| is_output(case, request))
        .filter(|request| output_text(case, request).is_some_and(|text| text.contains(HELD_TEXT)))
        .count();
    ensure!(
        terminal_count == 1,
        "duplicate terminal response after {} quiesced: {requests:?}",
        case.kind
    );
    ensure!(
        requests
            .iter()
            .filter(|request| { is_tool_activity(case, request) })
            .count()
            == 1,
        "duplicate tool activity after {} quiesced: {requests:?}",
        case.kind
    );
    let prompts = rpc_audit(&root.path().join("rpc-audit.jsonl"), false)?
        .into_iter()
        .filter(|request| request["method"] == "session/prompt")
        .count();
    ensure!(
        prompts == 1,
        "expected one ACP prompt for {}, got {prompts}",
        case.kind
    );
    Ok(())
}

#[tokio::test]
async fn mattermost_socket_typing_refreshes_only_while_the_thread_turn_is_held() -> Result<()> {
    let case = PROTOCOLS
        .iter()
        .find(|case| case.kind == "mattermost")
        .unwrap();
    let (mut running, root) = RunningReplay::start(case, true).await?;
    let result: Result<()> = async {
        running.dispatch(case, "question", 302).await;
        wait_for_file(&root.path().join("prompt-started"), "held ACP prompt start").await?;
        let fixture = &running.fixture;
        let start = fixture
            .wait_for_socket_input("Mattermost typing", |frame| {
                frame["action"] == "user_typing"
            })
            .await?;
        let sequence = start["seq"].as_u64().context("typing sequence number")?;
        ensure!(sequence > 1, "typing reused the authentication sequence");
        let refresh = fixture
            .wait_for_socket_input("Mattermost typing refresh", |frame| {
                frame["action"] == "user_typing"
                    && frame["seq"].as_u64().is_some_and(|seq| seq > sequence)
            })
            .await?;
        for frame in [&start, &refresh] {
            ensure!(frame["data"]["channel_id"] == ROOM, "{frame:?}");
            ensure!(frame["data"]["parent_id"] == ROOT, "{frame:?}");
        }
        let last = refresh["seq"].as_u64().unwrap();
        std::fs::write(root.path().join("prompt-release"), "release")?;
        let reply = fixture
            .wait_for_request("Mattermost terminal response", |request| {
                is_output(case, request) && output_text(case, request) == Some(HELD_TEXT)
            })
            .await?;
        assert_routing(case, &reply, 302)?;
        ensure!(
            fixture
                .wait_for_socket_input("unexpected typing after reply", |frame| {
                    frame["action"] == "user_typing"
                        && frame["seq"].as_u64().is_some_and(|seq| seq > last)
                })
                .await
                .is_err(),
            "Mattermost typing continued after the reply"
        );
        Ok(())
    }
    .await;
    let cleanup = running.cleanup().await;
    result?;
    cleanup?;
    Ok(())
}

#[tokio::test]
async fn slack_socket_typing_sets_and_clears_thread_status_around_held_turn() -> Result<()> {
    let case = PROTOCOLS.iter().find(|case| case.kind == "slack").unwrap();
    let (mut running, root) = RunningReplay::start(case, true).await?;
    let result: Result<()> = async {
        running.dispatch(case, "question", 301).await;
        wait_for_file(&root.path().join("prompt-started"), "held ACP prompt start").await?;
        let started = running
            .fixture
            .wait_for_request("Slack thinking status", |request| {
                request.path.ends_with("assistant.threads.setStatus")
                    && request.body["status"] == "is thinking"
            })
            .await?;
        ensure!(started.method == "POST", "{started:?}");
        ensure!(started.body["channel_id"] == ROOM, "{started:?}");
        ensure!(started.body["thread_ts"] == SLACK_THREAD, "{started:?}");
        ensure!(
            running.fixture.requests().await.iter().all(|request| {
                request.path.ends_with("assistant.threads.setStatus")
                    || !is_output(case, request)
                    || output_text(case, request) != Some(HELD_TEXT)
            }),
            "terminal response escaped before turn release"
        );

        std::fs::write(root.path().join("prompt-release"), "release")?;
        let terminal = running
            .fixture
            .wait_for_request("Slack terminal response", |request| {
                is_output(case, request) && output_text(case, request) == Some(HELD_TEXT)
            })
            .await?;
        let cleared = running
            .fixture
            .wait_for_request("Slack cleared thread status", |request| {
                request.ordinal > started.ordinal
                    && request.path.ends_with("assistant.threads.setStatus")
                    && request.body["status"] == ""
            })
            .await?;
        ensure!(cleared.method == "POST", "{cleared:?}");
        ensure!(cleared.body["channel_id"] == ROOM, "{cleared:?}");
        ensure!(cleared.body["thread_ts"] == SLACK_THREAD, "{cleared:?}");
        ensure!(
            started.ordinal < cleared.ordinal,
            "expected typing start before clear, got {started:?}, {cleared:?}"
        );
        ensure!(terminal.ordinal > started.ordinal, "{terminal:?}");
        Ok(())
    }
    .await;
    let cleanup = running.cleanup().await;
    result?;
    cleanup?;
    Ok(())
}

#[tokio::test]
async fn slack_wire_keeps_heading_separate_from_following_prose() -> Result<()> {
    let case = PROTOCOLS.iter().find(|case| case.kind == "slack").unwrap();
    let (mut running, root) = RunningReplay::start(case, true).await?;
    let result: Result<()> = async {
        let reply = "# Build check\n\n**Result:** Passed.\n\n## Next\n\nPlain footer.";
        std::fs::write(
            root.path().join("held-script.json"),
            json!([{"text": reply, "stopReason": "end_turn"}]).to_string(),
        )?;
        let id = 100;
        running.dispatch(case, "question", id).await;
        let message = running
            .fixture
            .wait_for_request("formatted reply", |request| {
                is_output(case, request)
                    && output_text(case, request).is_some_and(|text| text.contains("Plain footer."))
            })
            .await?;
        assert_routing(case, &message, id)?;
        ensure!(
            output_text(case, &message)
                == Some("*Build check*\n\n*Result:* Passed.\n\n*Next*\n\nPlain footer."),
            "unexpected Slack heading boundaries: {:?}",
            output_text(case, &message)
        );
        Ok(())
    }
    .await;
    let cleanup = running.cleanup().await;
    result?;
    cleanup?;
    Ok(())
}

#[tokio::test]
async fn threaded_reply_connector_contract() -> Result<()> {
    use threaded_reply as expected;

    for case in &PROTOCOLS {
        let id = 300;
        let (mut running, root) = RunningReplay::start_with_fixture(case, true, false, None, None, true).await?;
        std::fs::write(root.path().join("held-script.json"), expected::SCRIPT)?;
        running.dispatch(case, "check the build", id).await;
        let terminal = running
            .fixture
            .wait_for_request("threaded reply", |request| {
                is_output(case, request)
                    && output_text(case, request)
                        .is_some_and(|text| text.contains(expected::FINAL_MARKER))
            })
            .await;
        let requests = running.cleanup().await?;
        let terminal = terminal?;
        assert_routing(case, &terminal, id)?;
        for request in &requests {
            expected::assert_no_output(case.kind, &request.body.to_string());
        }

        let posts: Vec<_> = requests
            .iter()
            .filter(|r| is_output(case, r) && r.method == "POST")
            .collect();
        ensure!(
            posts.len() == 2,
            "{} expected one activity post and one final reply: {posts:?}",
            case.kind
        );
        assert_activity_routing(case, posts[0], id)?;
        ensure!(
            posts[1].ordinal == terminal.ordinal,
            "{} final reply wasn't the last post",
            case.kind
        );
        let edits: Vec<_> = requests
            .iter()
            .filter(|r| match case.kind {
                "telegram" => r.path.ends_with("editMessageText") && r.body["message_id"] == 17,
                "slack" => r.path.ends_with("chat.update") && r.body["ts"] == "1740000002.000001",
                "mattermost" => r.method == "PUT" && r.path.ends_with("/api/v4/posts/17/patch"),
                "discord" => {
                    r.method == "PATCH" && r.path == format!("/api/v10/channels/{ROOM}/messages/17")
                }
                _ => unreachable!(),
            })
            .collect();
        let last = edits
            .last()
            .with_context(|| format!("{} never edited its activity: {requests:?}", case.kind))?;
        ensure!(
            last.ordinal < terminal.ordinal,
            "{} settled activity after the final reply",
            case.kind
        );
        let activity = if case.kind == "slack" {
            fn slack_text(value: &Value, text: &mut String) {
                if let Some(piece) = value["text"].as_str() {
                    text.push_str(piece);
                    text.push('\n');
                }
                if let Some(children) = value["elements"].as_array() {
                    for child in children {
                        slack_text(child, text);
                    }
                }
            }
            let mut text = String::new();
            for block in last.body["blocks"]
                .as_array()
                .context("missing Slack activity blocks")?
            {
                slack_text(block, &mut text);
            }
            text
        } else {
            output_text(case, last)
                .context("missing activity text")?
                .replace('\\', "")
        };
        expected::assert_activity(case.kind, &activity.replace("**", ""));
        assert_final_reply_markup(case, &terminal)?;
    }
    Ok(())
}

fn assert_final_reply_markup(case: &ProtocolCase, terminal: &RecordedRequest) -> Result<()> {
    use threaded_reply as expected;

    let text = output_text(case, terminal).context("missing final reply text")?;
    match case.kind {
        "telegram" => {
            ensure!(terminal.body["parse_mode"] == "HTML", "{terminal:?}");
            expected::assert_html_reply(text);
            ensure!(
                text.contains(r#"<pre><code class="language-rust">"#),
                "{terminal:?}"
            );
        }
        "slack" => {
            ensure!(
                text.contains(&format!("<{}|Runbook>", expected::LINK)),
                "{terminal:?}"
            );
            ensure!(
                text.split("```")
                    .nth(1)
                    .is_some_and(|code| code.contains(expected::CODE))
                    && text.matches("```").count() == 2,
                "{terminal:?}"
            );
        }
        "discord" | "mattermost" => {
            use pulldown_cmark::{Event, Parser, Tag};
            let mut link = false;
            let mut code = false;
            let mut in_block = false;
            for event in Parser::new(text) {
                match event {
                    Event::Start(Tag::Link { dest_url, .. }) => {
                        link |= dest_url.as_ref() == expected::LINK
                    }
                    Event::Start(Tag::CodeBlock(_)) => in_block = true,
                    Event::End(pulldown_cmark::TagEnd::CodeBlock) => in_block = false,
                    Event::Text(s) if in_block => code |= s.trim_end() == expected::CODE,
                    _ => {}
                }
            }
            ensure!(link && code, "{terminal:?}");
        }
        _ => unreachable!(),
    }
    Ok(())
}

async fn formatted_wire_reply(kind: &str, reply: &str, end: &str) -> Result<Vec<String>> {
    let case = PROTOCOLS.iter().find(|case| case.kind == kind).unwrap();
    let (mut running, root) = RunningReplay::start(case, true).await?;
    let result: Result<Vec<String>> = async {
        std::fs::write(
            root.path().join("held-script.json"),
            json!([{"text": reply, "stopReason": "end_turn"}]).to_string(),
        )?;
        running.dispatch(case, "question", 100).await;
        running
            .fixture
            .wait_for_request("final reply", |r| {
                is_output(case, r) && output_text(case, r).is_some_and(|t| t.contains(end))
            })
            .await?;
        let mut posts = Vec::new();
        for request in running
            .fixture
            .requests()
            .await
            .iter()
            .filter(|r| is_output(case, r))
        {
            assert_routing(case, request, 100)?;
            posts.push(output_text(case, request).unwrap().to_owned());
        }
        Ok(posts)
    }
    .await;
    let cleanup = running.cleanup().await;
    let posts = result?;
    cleanup?;
    Ok(posts)
}

#[tokio::test]
async fn slack_and_discord_wire_keep_long_code_blocks_and_links_renderable() -> Result<()> {
    for kind in ["slack", "discord"] {
        let link = "[Runbook](https://example.invalid/guide)";
        let native_link = if kind == "slack" {
            "<https://example.invalid/guide|Runbook>"
        } else {
            link
        };
        for rows in [4, 255] {
            let code: String = (0..rows)
                .map(|n| format!("    let row_{n:03} = \"format control\";\n"))
                .collect();
            let reply = format!("# Build check\n\n{link}\n\n```rust\n{code}```\n\nPlain footer.");
            let posts = formatted_wire_reply(kind, &reply, "Plain footer.").await?;
            assert_eq!(posts.len() > 1, rows > 4, "{kind}");
            assert!(
                posts.iter().any(|p| p.contains(native_link)),
                "{kind} lost its link"
            );
            let mut actual = String::new();
            for post in &posts {
                assert!(post.encode_utf16().count() <= if kind == "slack" { 4000 } else { 1900 });
                if let Some((_, fenced)) = post.split_once(if kind == "slack" {
                    "```\n"
                } else {
                    "```rust\n"
                }) {
                    let (body, after) = fenced.split_once("```").expect("unclosed fence");
                    assert!(body.starts_with("    let row_") && !body.contains("Plain footer."));
                    assert!(!after.contains("```"));
                    actual.push_str(if kind == "slack" {
                        body.strip_suffix('\n').unwrap()
                    } else {
                        body
                    });
                } else {
                    assert!(!post.contains("```"));
                }
            }
            assert_eq!(
                actual, code,
                "{kind} changed code bytes or split code lines"
            );
            assert!(posts.last().unwrap().ends_with("Plain footer."));
        }
    }
    Ok(())
}

#[tokio::test]
async fn slack_wire_resolves_reference_links_before_splitting() -> Result<()> {
    let reply = format!(
        "[**Runbook**][guide] [Guide][] [Guide]\n\n{}\n\n[guide]: https://example.invalid/guide?a=1&amp;b=2\n\nPlain footer.",
        "x".repeat(3900)
    );
    let posts = formatted_wire_reply("slack", &reply, "Plain footer.").await?;
    assert!(posts.len() > 1);
    assert!(
        posts[0].contains("<https://example.invalid/guide?a=1&amp;b=2|*Runbook*>"),
        "reference link lost its destination"
    );
    assert_eq!(
        posts[0]
            .matches("<https://example.invalid/guide?a=1&amp;b=2|Guide>")
            .count(),
        2
    );
    assert!(posts.last().unwrap().ends_with("Plain footer."));
    Ok(())
}

#[tokio::test]
async fn slack_wire_renders_single_post_with_multibyte_text() -> Result<()> {
    let reply = format!(
        "**Bold** [Example](https://example.invalid/)\n\n{}\n\nPlain footer.",
        "界".repeat(1283)
    );
    assert!(reply.len() > 3900 && reply.encode_utf16().count() < 3900);
    let posts = formatted_wire_reply("slack", &reply, "Plain footer.").await?;
    assert_eq!(posts.len(), 1);
    assert!(posts[0].starts_with("*Bold* <https://example.invalid/|Example>"));
    Ok(())
}

#[tokio::test]
async fn discord_wire_keeps_joined_emoji_in_one_post() -> Result<()> {
    let reply = format!("{}👩🏽‍💻\n\nPlain footer.", "a".repeat(1898));
    let posts = formatted_wire_reply("discord", &reply, "Plain footer.").await?;
    assert_eq!(posts.len(), 2);
    assert!(posts[1].starts_with("👩🏽‍💻"));
    assert_eq!(posts.concat(), reply);
    Ok(())
}

#[tokio::test]
async fn http_wire_replay_common_local_commands_use_real_ingress_and_outbound_api() {
    assert_protocol_closure();
    for case in &PROTOCOLS {
        common_local_commands(case).await.unwrap();
    }
}

#[tokio::test]
async fn http_wire_replay_advertised_controls_use_real_ingress_without_prompts() {
    assert_protocol_closure();
    for case in &PROTOCOLS {
        advertised_controls(case).await.unwrap();
    }
}

#[tokio::test]
async fn chat_model_overview_uses_advertised_modes_and_keeps_copyable_rows() -> Result<()> {
    for case in PROTOCOLS.iter().filter(|case| case.kind != "telegram") {
        let (mut running, root) = RunningReplay::start(case, false).await?;
        running.dispatch(case, "/model", 171).await;
        let result: Result<()> = async {
            let reply = running
                .fixture
                .wait_for_request("model overview", |request| is_output(case, request))
                .await?;
            assert_routing(case, &reply, 171)?;
            let text = output_text(case, &reply).context("Missing model overview")?;
            ensure!(text.contains("Mode:") && text.contains("`build`"), "{text}");
            ensure!(!text.contains("currentModeId"), "{text}");
            Ok(())
        }
        .await;
        let cleanup = running.cleanup().await;
        result?;
        cleanup?;
        let audit = rpc_audit(&root.path().join("rpc-audit.jsonl"), false)?;
        ensure!(
            !audit.iter().any(|row| matches!(
                row["method"].as_str(),
                Some("session/prompt" | "session/set_mode" | "session/set_config_option")
            )),
            "model overview unexpectedly mutated or prompted the session: {audit:?}"
        );

        let ids: Vec<_> = (0..19)
            .map(|i| format!("vendor/model-{i:02}-{}", "p".repeat(64)))
            .collect();
        let models: Vec<_> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| json!({"value":id,"name":format!("Model {i:02} {}", "界".repeat(48))}))
            .collect();
        let options = json!([
            {"id":"backend-model","category":"model","currentValue":ids[0],"options":[{"name":"Vendor","options":models}]},
            {"id":"effort","currentValue":"gentle","options":[{"value":"gentle","name":"Gentle"},{"value":"full","name":"Full"}]},
            {"id":"alternate","category":"thought_level","currentValue":"other","options":[{"value":"other","name":"Ignored effort"}]}
        ]);
        let (mut running, root) = RunningReplay::start_with_controls(case, options).await?;
        let result: Result<()> = async {
            running.dispatch(case, "/model", 172).await;
            running
                .fixture
                .wait_for_request("last model overview row", |request| {
                    is_output(case, request)
                        && output_text(case, request).is_some_and(|text| text.contains("`/effort full`"))
                })
                .await?;
            let requests = running.fixture.requests().await;
            let overview: Vec<_> = requests.iter().filter(|request| is_output(case, request)).collect();
            ensure!(overview.len() > 1, "long overview fit in one reply");
            let mut text = String::new();
            for post in overview {
                assert_routing(case, post, 172)?;
                let body = output_text(case, post).context("Missing overview text")?;
                ensure!(body.encode_utf16().count() <= 1900, "oversized reply");
                text.push_str(body);
                text.push('\n');
            }
            ensure!(text.contains("Reasoning effort: `Gentle`"), "{text}");
            ensure!(!text.contains("Ignored effort") && !text.contains("currentValue"), "{text}");
            ensure!(text.contains("and 3 more choices"), "{text}");
            for (i, id) in ids.iter().enumerate() {
                let count = text.matches(&format!("`/model {id}`")).count();
                ensure!(count == usize::from(i < 16), "incomplete or duplicate row {id}");
            }
            running.dispatch(case, "/effort full", 173).await;
            let reply = running
                .fixture
                .wait_for_request("effort setter result", |request| {
                    is_output(case, request)
                        && output_text(case, request).is_some_and(|body| body.contains(r#""currentValue":"full""#))
                })
                .await?;
            assert_routing(case, &reply, 173)?;
            Ok(())
        }
        .await;
        let cleanup = running.cleanup().await;
        result?;
        cleanup?;
        let audit = rpc_audit(&root.path().join("rpc-audit.jsonl"), false)?;
        let sessions: Vec<_> = audit.iter().filter(|row| row["method"] == "session/new").collect();
        let setters: Vec<_> = audit.iter().filter(|row| row["method"] == "session/set_config_option").collect();
        ensure!(sessions.len() == 1, "overview and setter moved off the original session: {audit:?}");
        ensure!(
            setters.len() == 1
                && setters[0]["params"]["configId"] == "effort"
                && setters[0]["params"]["value"] == "full",
            "the advertised effort did not match the setter: {audit:?}"
        );
        ensure!(!audit.iter().any(|row| row["method"] == "session/prompt"), "{audit:?}");
    }
    Ok(())
}

#[tokio::test]
async fn http_wire_replay_picker_disabled_commands_are_explicit_and_do_not_open_acp() {
    assert_protocol_closure();
    for case in &PROTOCOLS {
        picker_disabled_commands(case).await.unwrap();
    }
}

#[tokio::test]
async fn http_wire_replay_cancellation_reaches_acp_from_held_real_ingress() {
    assert_protocol_closure();
    for case in &PROTOCOLS {
        held_turn_cancellation(case).await.unwrap();
    }
}

#[tokio::test]
async fn http_wire_replay_holds_after_real_tool_activity_then_releases_terminal_response() {
    assert_protocol_closure();
    for case in &PROTOCOLS {
        held_tool_activity(case).await.unwrap();
    }
}

#[tokio::test]
async fn replay_cleanup_propagates_platform_task_failure() {
    let (mut running, _root) = RunningReplay::start(&PROTOCOLS[0], false).await.unwrap();
    running.platform.abort();
    let _ = (&mut running.platform).await;
    running.platform = tokio::spawn(async { anyhow::bail!("fixture platform failed") });

    let error = running.cleanup().await.unwrap_err();
    assert!(
        error.to_string().contains("fixture platform failed"),
        "{error:#}"
    );
}

#[tokio::test]
async fn replay_cleanup_stops_server_after_platform_task_failure() {
    let (mut running, _root) = RunningReplay::start(&PROTOCOLS[0], false).await.unwrap();
    running.platform.abort();

    assert!(running.cleanup().await.is_err());
    timeout(Duration::from_secs(1), async {
        while !running.server.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cleanup must stop the replay server after platform failure");
}

#[tokio::test]
async fn discord_generated_attachment_replies_to_originating_prompt() -> Result<()> {
    let case = PROTOCOLS
        .iter()
        .find(|case| case.kind == "discord")
        .unwrap();
    let (mut running, root) = RunningReplay::start(case, true).await?;
    let id = 100;
    let bytes = b"An attachment from the agent.\n";
    let result: Result<_> = async {
        std::fs::write(root.path().join("notes.txt"), bytes)?;
        std::fs::write(
            root.path().join("held-script.json"),
            json!([{"text": "Here are the notes. [DOCLIBRARY_DOC]notes.txt[/DOCLIBRARY_DOC]", "stopReason": "end_turn"}]).to_string(),
        )?;
        running.dispatch(case, "Generate the notes as a file.", id).await;
        running.fixture.wait_for_request("Discord text reply", |request| {
            request.body["content"].as_str().is_some_and(|value| value.contains("Here are the notes."))
        }).await
    }.await;
    let captured = running.cleanup().await;
    let reply = result?;
    assert_routing(case, &reply, id)?;
    let captured = captured?;
    let uploads: Vec<_> = captured
        .iter()
        .filter(|request| request.body.get("multipart").is_some())
        .collect();
    assert_eq!(uploads.len(), 1, "{captured:?}");
    let upload = uploads[0];
    assert_eq!(upload.method, "POST");
    assert_eq!(upload.path, reply.path);
    assert!(upload.ordinal < reply.ordinal);
    let multipart = &upload.body["multipart"];
    assert_eq!(
        multipart["file"],
        json!({"name": "notes.txt", "bytes": bytes})
    );
    assert_eq!(
        multipart["payload_json"]["attachments"],
        json!([{"id": 0, "filename": "notes.txt"}])
    );
    assert_eq!(
        multipart["payload_json"]["allowed_mentions"],
        json!({"parse": []})
    );
    println!(
        "DISCORD_CAPTURE {}",
        json!({"attachment": multipart, "reply": reply.body})
    );
    let prompts = rpc_audit(&root.path().join("rpc-audit.jsonl"), false)?
        .into_iter()
        .filter(|request| request["method"] == "session/prompt")
        .count();
    assert_eq!(prompts, 1);
    assert_eq!(
        multipart["payload_json"]["message_reference"],
        json!({"message_id": format!("discord-{id}"), "fail_if_not_exists": false})
    );
    Ok(())
}

#[path = "connectors/conversation_access.rs"]
mod conversation_access;
