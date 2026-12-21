use axum::{
    Json, Router,
    extract::{
        OriginalUri, Request, State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{any, get},
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use soulsteads_messaging::{config, connectors::http::Platform, runtime::Bridge};
use std::{
    collections::BTreeMap,
    future::IntoFuture,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Mutex, watch};

const SLACK_TEAM: &str = "TTEAM";
const SLACK_THREAD: &str = "1740000000.000001";
const WITHHOLD_DISCORD_ACK: &str = "SOULSTEADS_TEST_WITHHOLD_DISCORD_ACK";

#[derive(Clone)]
struct Fixture {
    kind: String,
    admission_probe: bool,
    withhold_first_discord_ack: bool,
    base: String,
    connections: Arc<AtomicUsize>,
    gateway_attempts: Arc<AtomicUsize>,
    inputs: Arc<Mutex<Vec<Value>>>,
    outputs: Arc<Mutex<Vec<Value>>>,
}
async fn http(State(state): State<Fixture>, request: Request) -> Json<Value> {
    let path = request.uri().path().to_owned();
    let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if path.contains("posts") || path.contains("postMessage") || path.contains("/messages") {
        state.outputs.lock().await.push(body);
    }
    Json(if path.ends_with("gateway/bot") {
        json!({"url":state.base.replace("http:","ws:")})
    } else if path.ends_with("apps.connections.open") {
        json!({"ok":true,"url":state.base.replace("http:","ws:")+"/socket"})
    } else if path.ends_with("auth.test") {
        json!({"ok":true,"user_id":"UBOT","team_id":SLACK_TEAM})
    } else if path.ends_with("chat.postMessage") {
        json!({"ok":true,"ts":"1740000002.000001"})
    } else {
        json!({"id":"BOT","username":"bridge","ok":true,"ts":"42"})
    })
}
async fn upgrade(
    State(state): State<Fixture>,
    OriginalUri(uri): OriginalUri,
    socket: WebSocketUpgrade,
) -> Response {
    if state.kind == "discord" {
        assert_eq!(
            uri.path_and_query().unwrap().as_str(),
            "/?v=10&encoding=json"
        );
        // A rejected upgrade must be visible and then retried, never mistaken
        // for READY. A response body must not escape into diagnostics.
        if state.gateway_attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            return (StatusCode::BAD_REQUEST, "fixture-private-upgrade-body").into_response();
        }
    }
    socket
        .on_upgrade(move |socket| conversation(socket, state))
        .into_response()
}
async fn conversation(mut socket: WebSocket, state: Fixture) {
    let connection = state.connections.fetch_add(1, Ordering::SeqCst);
    if state.kind == "discord" {
        tokio::time::sleep(Duration::from_millis(80)).await;
        socket
            .send(Message::Text(
                json!({"op":10,"d":{"heartbeat_interval":500}})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
    }
    if state.kind != "slack" {
        let first = socket.next().await.unwrap().unwrap();
        state
            .inputs
            .lock()
            .await
            .push(serde_json::from_str(first.to_text().unwrap()).unwrap());
    }
    if state.kind == "discord" {
        let dispatch = if connection == 0 {
            json!({"op":0,"t":"READY","s":7,"d":{"session_id":"resume-fixture"}})
        } else {
            json!({"op":0,"t":"RESUMED","s":7,"d":{}})
        };
        socket
            .send(Message::Text(dispatch.to_string().into()))
            .await
            .unwrap();
    }
    if state.kind == "mattermost" && !state.admission_probe {
        // Mattermost broadcasts remote-user typing independently of posts.
        // It must be tolerated without treating it as a prompt or reply.
        socket.send(Message::Text(json!({"event":"typing","data":{"user_id":"human","parent_id":"ROOT"},"broadcast":{"channel_id":"ROOM"}}).to_string().into())).await.unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    if state.admission_probe {
        socket.send(Message::Text(json!({"event":"posted","data":{"post":json!({"id":"denied", "channel_id":"DENIED", "user_id":"human", "message":"!oc must not run", "root_id":"DENIED_ROOT"}).to_string(),"channel_type":"O"}}).to_string().into())).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let event = match state.kind.as_str() {
        "mattermost" => {
            json!({"event":"posted","data":{"post":json!({"id":format!("m-{connection}"),"channel_id":"ROOM","user_id":"human","message":"!oc hello","root_id":"ROOT"}).to_string(),"channel_type":"O"}})
        }
        "slack" => {
            json!({
                "type":"events_api",
                "envelope_id":format!("e-{connection}"),
                "payload":{
                    "type":"event_callback",
                    "team_id":SLACK_TEAM,
                    "event":{
                        "type":"message","channel_type":"channel","channel":"CROOM",
                        "user":"UHUMAN","text":"!oc hello",
                        "ts":format!("1740000001.{connection:06}"),"thread_ts":SLACK_THREAD
                    }
                }
            })
        }
        _ => {
            json!({"op":0,"t":"MESSAGE_CREATE","s":8,"d":{"id":format!("m-{connection}"),"channel_id":"ROOM","author":{"id":"human"},"content":"!oc hello","guild_id":"GUILD"}})
        }
    };
    if state.kind == "mattermost" {
        let denied = json!({"event":"posted","data":{"post":json!({"id":"denied","channel_id":"UNLISTED","user_id":"human","message":"!oc rejected"}).to_string(),"channel_type":"O"}});
        socket
            .send(Message::Text(denied.to_string().into()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    socket
        .send(Message::Text(event.to_string().into()))
        .await
        .unwrap();
    if state.kind == "slack" {
        let ack = socket.next().await.unwrap().unwrap();
        state
            .inputs
            .lock()
            .await
            .push(serde_json::from_str(ack.to_text().unwrap()).unwrap());
    }
    let withhold_ack =
        state.kind == "discord" && connection == 0 && state.withhold_first_discord_ack;
    let mut deadline = tokio::time::interval(Duration::from_millis(20));
    loop {
        tokio::select! {
            _ = deadline.tick() => {
                // In the heartbeat case, the peer stays open even after the
                // reply. Only the connector can initiate this reconnect.
                if !withhold_ack && state.outputs.lock().await.len() > connection {
                    break;
                }
            }
            message = socket.next() => {
                let Some(Ok(message)) = message else { return; };
                if let Message::Text(text) = message {
                    let value: Value = serde_json::from_str(&text).unwrap();
                    state.inputs.lock().await.push(value.clone());
                    if value["op"] == 1 && !withhold_ack {
                        let _ = socket.send(Message::Text(json!({"op":11}).to_string().into())).await;
                    }
                }
            }
        }
    }
    if connection == 0 && !state.admission_probe {
        if state.kind == "discord" {
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 1001,
                    reason: "fixture-private-close-reason".into(),
                })))
                .await;
        } else {
            let _ = socket.close().await;
        }
    } else {
        while socket.next().await.is_some() {}
    }
}

#[tokio::test]
async fn gateways_auth_ack_reconnect_resume_dispatch_acp_and_shutdown() {
    let withhold_discord_ack = std::env::var_os(WITHHOLD_DISCORD_ACK).is_some();
    for kind in ["mattermost", "slack", "discord"] {
        if withhold_discord_ack && kind != "discord" {
            continue;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Fixture {
            kind: kind.into(),
            admission_probe: false,
            withhold_first_discord_ack: withhold_discord_ack,
            base: base.clone(),
            connections: Arc::new(AtomicUsize::new(0)),
            gateway_attempts: Arc::new(AtomicUsize::new(0)),
            inputs: Arc::default(),
            outputs: Arc::default(),
        };
        let router = Router::new()
            .route("/", get(upgrade))
            .route("/socket", get(upgrade))
            .route("/api/v4/websocket", get(upgrade))
            .fallback(any(http))
            .with_state(state.clone());
        let server = tokio::spawn(axum::serve(listener, router).into_future());
        let directory = tempfile::tempdir().unwrap();
        let config=config::load(&json!({"rateLimitSeconds":0,"mattermost":{"allowedChannels":["ROOM"]},"sessionStorePath":directory.path().join("store.json"),"acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[]}}).to_string(),&BTreeMap::new()).unwrap();
        let bridge = Arc::new(
            Bridge::new(
                config,
                BTreeMap::from([("SLACK_APP_TOKEN".into(), "fixture-app-token".into())]),
                directory.path().join("sessions"),
            )
            .unwrap(),
        );
        let (sender, receiver) = watch::channel(false);
        let platform = Platform::new(kind, &base, "fixture-token", "", "");
        let runtime_bridge = bridge.clone();
        let mut task = tokio::spawn(async move { platform.run(runtime_bridge, receiver).await });
        tokio::select! {
            result = &mut task => panic!("{kind} connector exited before both replies: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(12), async {
                while state.outputs.lock().await.len() < 2 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }) => result.unwrap_or_else(|_| panic!("{kind} timed out waiting for both replies")),
        }
        sender.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let inputs = state.inputs.lock().await;
        let outputs = state.outputs.lock().await;
        assert_eq!(outputs.len(), 2, "{kind}");
        assert!(outputs.iter().all(|output| output[if kind == "slack" {
            "text"
        } else if kind == "discord" {
            "content"
        } else {
            "message"
        }] == "hello world"));
        match kind {
            "mattermost" => {
                assert_eq!(inputs[0]["action"], "authentication_challenge");
                assert_eq!(inputs[0]["data"]["token"], "fixture-token");
                assert_eq!(outputs[0]["root_id"], "ROOT");
            }
            "slack" => {
                assert_eq!(
                    *inputs,
                    [json!({"envelope_id":"e-0"}), json!({"envelope_id":"e-1"})]
                );
                for output in outputs.iter() {
                    assert_eq!(output["channel"], "CROOM");
                    assert_eq!(output["thread_ts"], SLACK_THREAD);
                }
            }
            _ => {
                assert_eq!(
                    state.gateway_attempts.load(Ordering::SeqCst),
                    3,
                    "one rejected canonical upgrade, one open, one resume"
                );
                assert_eq!(state.connections.load(Ordering::SeqCst), 2);
                if withhold_discord_ack {
                    assert!(
                        inputs.iter().any(|input| input["op"] == 1),
                        "the first ready connection must send a heartbeat"
                    );
                }
                assert_eq!(
                    inputs[0]["op"], 2,
                    "Identify must follow HELLO; no premature heartbeat"
                );
                assert!(inputs.iter().any(|input| input["op"] == 6
                    && input["d"]["session_id"] == "resume-fixture"
                    && input["d"]["seq"] == 8));
            }
        }
        bridge.shutdown().await.unwrap();
        server.abort();
    }
}

#[test]
fn discord_missing_heartbeat_ack_logs_ready_reason_and_resumes() {
    // Re-run only the native loopback test in a child so we can assert the
    // process's actual stderr without globally redirecting Rust test output.
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "gateways_auth_ack_reconnect_resume_dispatch_acp_and_shutdown",
            "--nocapture",
        ])
        .env(WITHHOLD_DISCORD_ACK, "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8(child.stderr).unwrap();
    let stdout = String::from_utf8(child.stdout).unwrap();
    assert!(child.status.success(), "{stdout}\n{stderr}");
    assert!(stdout.contains("1 passed"), "{stdout}");
    assert!(
        stderr.contains("Discord Gateway: READY; session established"),
        "{stderr}"
    );
    assert!(
        stderr.contains("Discord Gateway: RESUMED; session established"),
        "{stderr}"
    );
    assert!(
        stderr.lines().any(
            |line| line == "Discord Gateway: stage=ready; heartbeat ACK not received; retrying"
        ),
        "{stderr}"
    );
    for private in [
        "fixture-token",
        "fixture-private-upgrade-body",
        "resume-fixture",
    ] {
        assert!(!stderr.contains(private), "{stderr}");
    }
}

#[tokio::test]
async fn mattermost_live_socket_rejects_unlisted_before_acp_and_admits_allowed() {
    use std::os::unix::fs::PermissionsExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = Fixture {
        kind: "mattermost".into(),
        admission_probe: true,
        withhold_first_discord_ack: false,
        base: base.clone(),
        connections: Arc::new(AtomicUsize::new(0)),
        gateway_attempts: Arc::new(AtomicUsize::new(0)),
        inputs: Arc::default(),
        outputs: Arc::default(),
    };
    let router = Router::new()
        .route("/socket", get(upgrade))
        .route("/api/v4/websocket", get(upgrade))
        .fallback(any(http))
        .with_state(state.clone());
    let server = tokio::spawn(axum::serve(listener, router).into_future());
    let directory = tempfile::tempdir().unwrap();
    let marker = directory.path().join("acp-started");
    let wrapper = directory.path().join("acp-wrapper");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf started >> '{}'\nexec '{}' \"$@\"\n",
            marker.display(),
            env!("CARGO_BIN_EXE_acp-fixture")
        ),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let config=config::load(&json!({"rateLimitSeconds":0,"mattermost":{"allowedChannels":["ROOM"]},"sessionStorePath":directory.path().join("store.json"),"acp":{"command":wrapper,"args":[]}}).to_string(),&BTreeMap::new()).unwrap();
    let bridge =
        Arc::new(Bridge::new(config, BTreeMap::new(), directory.path().join("sessions")).unwrap());
    let (sender, receiver) = watch::channel(false);
    let platform = Platform::new("mattermost", &base, "fixture-token", "BOT", "");
    let b = bridge.clone();
    let task = tokio::spawn(async move { platform.run(b, receiver).await });
    // Wait for websocket connection, then the server sends both posts below.
    tokio::time::timeout(Duration::from_secs(5), async {
        while state.connections.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !state
            .outputs
            .lock()
            .await
            .iter()
            .any(|post| post["channel_id"] == "ROOM")
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        state.outputs.lock().await.len(),
        1,
        "only allowed event should post REST response"
    );
    assert!(marker.exists(), "allowed event should spawn ACP");
    let starts = std::fs::read_to_string(&marker).unwrap();
    assert_eq!(
        starts.matches("started").count(),
        1,
        "unlisted event must not spawn ACP"
    );
    sender.send(true).unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(3), task).await;
    bridge.shutdown().await.unwrap();
    server.abort();
}
#[tokio::test]
#[ignore = "requires a fresh loopback Fauxcord server (SOULSTEADS_FAUXCORD_URL)"]
async fn native_discord_replies_to_fauxcord_human_message() {
    const BOT: &str = "1111111111111111111";
    const HUMAN: &str = "2222222222222222222";
    const GUILD: &str = "9876543210987654321";
    const CHANNEL: &str = "1234567890123456789";
    const TOKEN: &str = "fixture-discord-token";
    let base = std::env::var("SOULSTEADS_FAUXCORD_URL").expect("fresh Fauxcord URL");
    let url = url::Url::parse(&base).unwrap();
    assert_eq!(url.scheme(), "http");
    assert_eq!(url.host_str(), Some("127.0.0.1"));
    assert!(url.username().is_empty() && url.password().is_none());
    assert!(url.path() == "/" && url.query().is_none() && url.fragment().is_none());
    let base = base.trim_end_matches('/');
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let setup = client
        .post(format!("{base}/_test/setup"))
        .json(&json!({
            "token":format!("Bot {TOKEN}"),
            "user":{"id":BOT,"username":"FixtureBot"},
            "guilds":[{"id":GUILD,"name":"Fixture Guild",
              "channels":[{"id":CHANNEL,"name":"general","type":0}]}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(setup.status().as_u16(), 201, "Fauxcord DB must be fresh");
    let user = client
        .post(format!("{base}/_test/users"))
        .json(&json!({"id":HUMAN,"username":"FixtureUser"}))
        .send()
        .await
        .unwrap();
    assert_eq!(user.status().as_u16(), 201);

    let discovery: Value = client
        .get(format!("{base}/api/v10/gateway/bot"))
        .header("Authorization", format!("Bot {TOKEN}"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(discovery["url"], base.replacen("http://", "ws://", 1));

    let directory = tempfile::tempdir().unwrap();
    let env = BTreeMap::from([("DISCORD_BOT_TOKEN".into(), TOKEN.into())]);
    let config = config::load(
        &json!({
            "rateLimitSeconds":0,
            "discord":{"enabled":true,"allowedUsers":[HUMAN]},
            "sessionStorePath":directory.path().join("store.json"),
            "acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[]}
        })
        .to_string(),
        &env,
    )
    .unwrap();
    let bridge = Arc::new(Bridge::new(config, env, directory.path().join("sessions")).unwrap());
    let (shutdown, receiver) = watch::channel(false);
    let platform = Platform::new("discord", base, TOKEN, "", "");
    let mut task = tokio::spawn(async move { platform.run(bridge, receiver).await });
    let messages = format!("{base}/_test/messages/{CHANNEL}");
    let before: Value = client
        .get(&messages)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(before["messages"], json!([]));

    let observed = tokio::select! {
        result = &mut task => panic!("native connector exited before reply: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                // A message sent before Gateway subscriptions are attached is not
                // replayed. Keep generating unique fixture events until one is delivered.
                let submitted = client.post(format!("{base}/_test/channels/{CHANNEL}/messages"))
                    .json(&json!({"content":"!oc hello","author":{"id":HUMAN}}))
                    .send().await.unwrap();
                assert_eq!(submitted.status().as_u16(), 201);
                tokio::time::sleep(Duration::from_millis(200)).await;
                let evidence: Value = client.get(&messages).send().await.unwrap()
                    .error_for_status().unwrap().json().await.unwrap();
                if evidence["messages"].as_array().unwrap().iter().any(|row| {
                    row["author_token"] == format!("Bot {TOKEN}") && row["content"] == "hello world"
                }) {
                    break;
                }
            }
        }) => result.is_ok(),
    };
    shutdown.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(
        observed,
        "Fauxcord did not receive the ACP-generated bot reply"
    );
}
