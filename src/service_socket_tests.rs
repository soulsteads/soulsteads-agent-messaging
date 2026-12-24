//! One real service, one authenticated Workspace, and account-free chat transports.
use super::*;
use axum::{
    Json, Router,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use tokio::{
    net::TcpListener,
    sync::{Mutex, oneshot},
};

const SLACK_BOT: &str = "xoxb-fixture-bot";
const SLACK_APP: &str = "xapp-fixture-app";
const DISCORD_BOT: &str = "fixture-discord-bot";
const TELEGRAM_BOT: &str = "123:fixture-telegram";
const THREAD: &str = "1740000000.000001";

#[derive(Clone)]
struct Fixture {
    ws: String,
    requests: Arc<Mutex<Vec<(&'static str, Value)>>>,
    followup: Option<Arc<tokio::sync::Notify>>,
}

fn auth(headers: &HeaderMap, value: &str) {
    assert_eq!(
        headers.get("authorization").and_then(|v| v.to_str().ok()),
        Some(value)
    );
}

async fn slack_identity(headers: HeaderMap) -> Json<Value> {
    auth(&headers, &format!("Bearer {SLACK_BOT}"));
    Json(json!({"ok":true,"user_id":"UBOT","team_id":"TFIXTURE","bot_id":"BFIXTURE"}))
}
async fn slack_bot_info(headers: HeaderMap) -> Json<Value> {
    auth(&headers, &format!("Bearer {SLACK_BOT}"));
    Json(json!({"ok":true,"bot":{"id":"BFIXTURE","app_id":"AFIXTURE"}}))
}
async fn slack_open(State(f): State<Fixture>, headers: HeaderMap) -> Json<Value> {
    auth(&headers, &format!("Bearer {SLACK_APP}"));
    Json(json!({"ok":true,"url":format!("{}/slack",f.ws)}))
}
async fn discord_identity(headers: HeaderMap) -> Json<Value> {
    auth(&headers, &format!("Bot {DISCORD_BOT}"));
    Json(json!({"id":"100","username":"fixture"}))
}
async fn discord_gateway(State(f): State<Fixture>, headers: HeaderMap) -> Json<Value> {
    auth(&headers, &format!("Bot {DISCORD_BOT}"));
    Json(json!({"url":f.ws}))
}
async fn slack_reply(
    State(f): State<Fixture>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    auth(&headers, &format!("Bearer {SLACK_BOT}"));
    f.requests.lock().await.push(("slack", body));
    Json(json!({"ok":true,"ts":"1740000002.000001"}))
}
async fn discord_reply(
    State(f): State<Fixture>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    auth(&headers, &format!("Bot {DISCORD_BOT}"));
    f.requests.lock().await.push(("discord", body));
    Json(json!({"id":"210"}))
}
async fn send(socket: &mut WebSocket, value: Value) {
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}
async fn receive(socket: &mut WebSocket) -> Option<Value> {
    while let Some(Ok(frame)) = socket.recv().await {
        if let Message::Text(text) = frame {
            return Some(serde_json::from_str(&text).unwrap());
        }
    }
    None
}
async fn slack_ws(State(f): State<Fixture>, upgrade: WebSocketUpgrade) -> Response {
    upgrade
        .on_upgrade(move |mut socket| async move {
            send(
                &mut socket,
                json!({"type":"hello","connection_info":{"app_id":"AFIXTURE"}}),
            )
            .await;
            send(
                &mut socket,
                json!({
                    "type":"events_api","envelope_id":"fixture-envelope","payload":{
                      "type":"event_callback","team_id":"TFIXTURE","api_app_id":"AFIXTURE","event":{
                        "type":"message","channel_type":"channel","channel":"CROOM","user":"UHUMAN",
                        "text":"!oc hello","ts":"1740000001.000001","thread_ts":THREAD
                      }
                    }
                }),
            )
            .await;
            if let Some(ack) = receive(&mut socket).await {
                f.requests.lock().await.push(("slack_ack", ack));
            }
            if let Some(followup) = &f.followup {
                f.requests.lock().await.push(("slack_connection", Value::Null));
                let mut ping = tokio::time::interval(Duration::from_secs(5));
                loop {
                    tokio::select! {
                        _ = followup.notified() => {
                            send(&mut socket, json!({
                                "type":"events_api","envelope_id":"fixture-after-failure","payload":{
                                    "type":"event_callback","team_id":"TFIXTURE","api_app_id":"AFIXTURE","event":{
                                        "type":"message","channel_type":"channel","channel":"CROOM","user":"UHUMAN",
                                        "text":"!oc Slack still works after Telegram failure","ts":"1740000003.000001","thread_ts":THREAD
                                    }
                                }
                            })).await;
                        }
                        _ = ping.tick() => {
                            if socket.send(Message::Ping(vec![1].into())).await.is_err() { break; }
                        }
                        message = receive(&mut socket) => {
                            let Some(message) = message else { break; };
                            if message["envelope_id"] == "fixture-after-failure" {
                                f.requests.lock().await.push(("slack_followup_ack", message));
                            }
                        }
                    }
                }
            } else {
                while receive(&mut socket).await.is_some() {}
            }
        })
        .into_response()
}
async fn discord_ws(State(f): State<Fixture>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(move |mut socket| async move {
        send(&mut socket,json!({"op":10,"d":{"heartbeat_interval":30000}})).await;
        if let Some(identify) = receive(&mut socket).await {
            f.requests.lock().await.push(("discord_identify",identify));
        }
        send(&mut socket,json!({"op":0,"t":"READY","s":1,"d":{"session_id":"fixture"}})).await;
        send(&mut socket,json!({"op":0,"t":"MESSAGE_CREATE","s":2,"d":{
            "id":"201","channel_id":"200","author":{"id":"111"},"content":"!oc hello","guild_id":"900"
        }})).await;
        while let Some(message) = receive(&mut socket).await {
            if message["op"] == 1 { send(&mut socket,json!({"op":11})).await; }
        }
    }).into_response()
}

async fn telegram_identity() -> Json<Value> {
    Json(
        json!({"ok":true,"result":{"id":123,"username":"fixture_bot","is_bot":true,"first_name":"Fixture"}}),
    )
}
async fn telegram_webhook() -> Json<Value> {
    Json(json!({"ok":true,"result":true}))
}
async fn telegram_updates(State(f): State<Fixture>) -> Json<Value> {
    {
        let mut requests = f.requests.lock().await;
        if !requests.iter().any(|(key, _)| *key == "telegram_poll") {
            requests.push(("telegram_poll", Value::Bool(true)));
        }
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    Json(json!({"ok":true,"result":[]}))
}
async fn mattermost_identity(headers: HeaderMap) -> Json<Value> {
    auth(&headers, "Bearer fixture-mattermost");
    Json(json!({"id":"fixture-mm","username":"bridge"}))
}
async fn mattermost_ws(State(f): State<Fixture>, upgrade: WebSocketUpgrade) -> Response {
    upgrade
        .on_upgrade(move |mut socket| async move {
            if let Some(challenge) = receive(&mut socket).await {
                assert_eq!(challenge["action"], "authentication_challenge");
                assert_eq!(challenge["data"]["token"], "fixture-mattermost");
                f.requests
                    .lock()
                    .await
                    .push(("mattermost_auth", Value::Bool(true)));
                send(&mut socket, json!({"status":"OK","seq_reply":1,"data":{}})).await;
            }
            while receive(&mut socket).await.is_some() {}
        })
        .into_response()
}
async fn matrix_versions() -> Json<Value> {
    Json(json!({"versions":["v1.12"],"unstable_features":{}}))
}
async fn matrix_identity(headers: HeaderMap) -> Json<Value> {
    auth(&headers, "Bearer fixture-matrix");
    Json(json!({"user_id":"@fixture:local","device_id":"FIXTURE-DEVICE"}))
}
async fn matrix_sync(State(f): State<Fixture>, headers: HeaderMap) -> Json<Value> {
    auth(&headers, "Bearer fixture-matrix");
    {
        let mut requests = f.requests.lock().await;
        if !requests.iter().any(|(key, _)| *key == "matrix_sync") {
            requests.push(("matrix_sync", Value::Bool(true)));
        }
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    Json(json!({"next_batch":"fixture","rooms":{"join":{},"invite":{},"leave":{}}}))
}

async fn whatsapp_ws(State(f): State<Fixture>, upgrade: WebSocketUpgrade) -> Response {
    upgrade
        .on_upgrade(move |mut socket| async move {
            if let Some(Ok(Message::Binary(frame))) = socket.recv().await {
                assert!(
                    frame.len() > 32,
                    "Expected a native WhatsApp Noise initiation"
                );
                f.requests
                    .lock()
                    .await
                    .push(("whatsapp_hello", Value::Bool(true)));
            }
            while socket.recv().await.is_some() {}
        })
        .into_response()
}

#[tokio::test]
async fn socket_connectors_share_one_authenticated_workspace() {
    let provider = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider_addr = provider.local_addr().unwrap();
    let origin = format!("http://{provider_addr}");
    let fixture = Fixture {
        ws: format!("ws://{provider_addr}"),
        requests: Arc::default(),
        followup: None,
    };
    let router = Router::new()
        .route(
            &format!("/bot{TELEGRAM_BOT}/getMe"),
            post(telegram_identity),
        )
        .route(
            &format!("/bot{TELEGRAM_BOT}/deleteWebhook"),
            post(telegram_webhook),
        )
        .route(
            &format!("/bot{TELEGRAM_BOT}/getUpdates"),
            post(telegram_updates),
        )
        .route("/api/v4/users/me", get(mattermost_identity))
        .route("/api/v4/websocket", get(mattermost_ws))
        .route("/_matrix/client/versions", get(matrix_versions))
        .route("/_matrix/client/v3/account/whoami", get(matrix_identity))
        .route("/_matrix/client/v3/sync", get(matrix_sync))
        .route("/api/auth.test", post(slack_identity))
        .route("/api/bots.info", get(slack_bot_info))
        .route("/api/apps.connections.open", post(slack_open))
        .route("/api/chat.postMessage", post(slack_reply))
        .route("/api/v10/users/@me", get(discord_identity))
        .route("/api/v10/gateway/bot", get(discord_gateway))
        .route("/api/v10/channels/200/messages", post(discord_reply))
        .route("/slack", get(slack_ws))
        .route("/whatsapp", get(whatsapp_ws))
        .route("/", get(discord_ws))
        .with_state(fixture.clone());
    let fixture_server = tokio::spawn(async move { axum::serve(provider, router).await.unwrap() });
    let cases = [
        (true, false, false, false),
        (false, true, false, false),
        (true, true, false, false),
    ];
    let sdk_cases = [
        (false, false, true, false),
        (true, true, true, false),
        (true, true, true, true),
    ];
    let sdk_cases = sdk_cases
        .into_iter()
        .filter(|_| cfg!(feature = "platform-sdks"));
    for (want_slack, want_discord, want_whatsapp, all) in cases.into_iter().chain(sdk_cases) {
        fixture.requests.lock().await.clear();
        let work = tempfile::tempdir().unwrap();
        let root = work.path().canonicalize().unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["agents", "agents/build", "workspace"] {
            let path = root.join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let reserve = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let workspace_origin = format!("http://{}", reserve.local_addr().unwrap());
        drop(reserve);
        let input = json!({
          "stateDir":root.join("agents"),
          "privateWorkspace":{
              "directory":root.join("workspace"),"origin":workspace_origin,
              "owner":"fixture-user","browserLogin":true,"agents":["build"]
          },
          "agents":[{"id":"build","config":{
              "slack":{"enabled":want_slack,"botToken":SLACK_BOT,"appToken":SLACK_APP,"allowedUsers":["UHUMAN"]},
              "discord":{"enabled":want_discord,"botToken":DISCORD_BOT,"allowedUsers":["111"]},
              "whatsapp":{"enabled":want_whatsapp,"allowedUsers":["12025550101"]},
              "telegram":{"enabled":all,"token":TELEGRAM_BOT,"allowedUsers":["901"]},
              "matrix":{"enabled":all,"homeserver":origin,"accessToken":"fixture-matrix","allowedUsers":["@human:local"]},
              "mattermost":{"enabled":all,"url":origin,"token":"fixture-mattermost","allowedUsers":["human"]},
              "acp":{"command":fixture_path::acp_fixture(),"args":[]}
          }}]
        });
        let mut gateway =
            soulsteads_messaging::gateway::Gateway::load(input.clone(), &BTreeMap::new()).unwrap();
        let config = gateway.workspace.take().unwrap();
        let mut agent = gateway.agents.pop().unwrap();
        let credentials = GatewaySocketCredentials::resolve(&mut agent.config);
        assert!(
            agent.config["slack"]["botToken"].is_null()
                && agent.config["slack"]["appToken"].is_null()
        );
        assert!(agent.config["discord"]["botToken"].is_null());
        let mut bridge = Bridge::new_for_gateway(
            agent.config,
            BTreeMap::new(),
            agent.state.join("sessions"),
            agent.home_link,
        )
        .unwrap();
        bridge.bind_workspace_state(&agent.state).unwrap();
        let bridge = Arc::new(bridge);
        let agents = [ServiceAgent {
            id: agent.id.clone(),
            socket_credentials: credentials,
            bridge: bridge.clone(),
            #[cfg(feature = "platform-sdks")]
            matrix_storage: agent.state.join("matrix"),
            #[cfg(feature = "platform-sdks")]
            gateway_state: Some(agent.state),
        }];
        let key = soulsteads_messaging::workspace::issue_access_key(&root.join("workspace"), false)
            .unwrap();
        let manifest = root.join("gateway.json");
        std::fs::write(&manifest, input.to_string()).unwrap();
        std::fs::set_permissions(&manifest, std::fs::Permissions::from_mode(0o600)).unwrap();
        let editor = WorkspaceEditor::open(&manifest, &config, BTreeMap::new(), &input).unwrap();
        let manifest_path = manifest;
        let bindings = BTreeMap::from([("build".into(), bridge)]);
        let (stop_tx, stop_rx) = oneshot::channel();
        let mut run = tokio::spawn({
            let origin = origin.clone();
            async move {
                serve_agents_until(
                    &agents,
                    true,
                    Some((config, bindings, Some(editor))),
                    ProviderOrigins {
                        fixture: Some(origin),
                    },
                    async {
                        let _ = stop_rx.await;
                        Ok(())
                    },
                )
                .await
            }
        });
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let verify =
            async {
                let page = format!("{workspace_origin}/login");
                while !client
                    .get(&page)
                    .send()
                    .await
                    .is_ok_and(|r| r.status() == StatusCode::OK)
                {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
                let response = client
                    .post(&page)
                    .header("origin", &workspace_origin)
                    .form(&[("access_key", key)])
                    .send()
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::SEE_OTHER);
                let cookie = response.headers()["set-cookie"]
                    .to_str()
                    .unwrap()
                    .split(';')
                    .next()
                    .unwrap()
                    .to_owned();
                let page = client
                    .get(format!("{workspace_origin}/"))
                    .header("cookie", &cookie)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(page.status(), StatusCode::OK);
                assert!(page.text().await.unwrap().contains("open-configuration"));
                let chat = client
                    .get(format!("{workspace_origin}/api/agents/build/chat"))
                    .header("cookie", &cookie)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(chat.status(), StatusCode::OK);
                let settings = client
                    .get(format!("{workspace_origin}/api/configuration"))
                    .header("cookie", &cookie)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(settings.status(), StatusCode::OK);
                let settings = settings.text().await.unwrap();
                for token in [
                    SLACK_BOT,
                    SLACK_APP,
                    DISCORD_BOT,
                    TELEGRAM_BOT,
                    "fixture-matrix",
                    "fixture-mattermost",
                ] {
                    assert!(!settings.contains(token));
                }
                let data: Value = serde_json::from_str(&settings).unwrap();
                let cards = data["agents"][0]["connectors"].as_array().unwrap();
                for (id, enabled) in [("slack", want_slack), ("discord", want_discord)] {
                    let card = cards.iter().find(|c| c["id"] == id).unwrap();
                    assert!(card.get("unavailable").is_none());
                    assert_eq!(card["credentialConfigured"], true);
                    assert_eq!(
                        card["setupConfigured"], true,
                        "saved fields are complete regardless of whether the connector is enabled"
                    );
                    assert!(
                        card["fields"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|f| f["key"] == "enabled" && f["value"] == enabled)
                    );
                }
                let mut revision = data["revision"].clone();
                let whatsapp = cards.iter().find(|c| c["id"] == "whatsapp").unwrap();
                assert_eq!(
                    whatsapp.get("unavailable").is_none(),
                    cfg!(feature = "platform-sdks")
                );
                if all {
                    for connector in [
                        "telegram",
                        "matrix",
                        "mattermost",
                        "slack",
                        "discord",
                        "whatsapp",
                    ] {
                        let card = cards.iter().find(|c| c["id"] == connector).unwrap();
                        assert!(
                            card["fields"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .any(|f| f["key"] == "enabled" && f["value"] == true)
                        );
                    }
                }
                if want_whatsapp {
                    assert!(
                        whatsapp["fields"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|f| f["key"] == "enabled" && f["value"] == true)
                    );
                    assert!(!settings.contains("authFolder") && !settings.contains("pairing-qr"));
                }
                for (connector, values) in [
                    ("slack", json!({"allowDirectMessages":false})),
                    ("discord", json!({"allowedUsers":["111","112"]})),
                ] {
                    let response = client
                        .patch(format!("{workspace_origin}/api/configuration"))
                        .header("cookie", &cookie)
                        .header("origin", &workspace_origin)
                        .json(
                            &json!({"kind":"connector","agent":"build","connector":connector,
                            "revision":revision,"values":values}),
                        )
                        .send()
                        .await
                        .unwrap();
                    assert_eq!(response.status(), StatusCode::OK);
                    let data: Value = response.json().await.unwrap();
                    assert_eq!(data["pendingRestart"], true);
                    assert_ne!(data["revision"], revision);
                    revision = data["revision"].clone();
                }
                if want_whatsapp {
                    let response = client
                        .patch(format!("{workspace_origin}/api/configuration"))
                        .header("cookie", &cookie)
                        .header("origin", &workspace_origin)
                        .json(
                            &json!({"kind":"connector","agent":"build","connector":"whatsapp",
                            "revision":revision,"values":{"respondToOthers":false}}),
                        )
                        .send()
                        .await
                        .unwrap();
                    assert_eq!(response.status(), StatusCode::OK);
                }
                if all {
                    let snapshot: Value = client
                        .get(format!("{workspace_origin}/api/configuration"))
                        .header("cookie", &cookie)
                        .send()
                        .await
                        .unwrap()
                        .json()
                        .await
                        .unwrap();
                    let mut revision = snapshot["revision"].clone();
                    for (connector, values) in [
                        ("telegram", json!({"respondToReplies":false})),
                        ("matrix", json!({"formatHtml":true})),
                        ("mattermost", json!({"respondToMentions":false})),
                        ("web", json!({"attachments.enabled":true})),
                    ] {
                        let response = client
                            .patch(format!("{workspace_origin}/api/configuration"))
                            .header("cookie", &cookie)
                            .header("origin", &workspace_origin)
                            .json(
                                &json!({"kind":"connector","agent":"build","connector":connector,
                            "revision":revision,"values":values}),
                            )
                            .send()
                            .await
                            .unwrap();
                        assert_eq!(
                            response.status(),
                            StatusCode::OK,
                            "{connector} shared Workspace save"
                        );
                        let result: Value = response.json().await.unwrap();
                        assert_eq!(result["pendingRestart"], true);
                        revision = result["revision"].clone();
                    }
                }
                let persisted: Value =
                    serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
                assert_eq!(
                    persisted["agents"][0]["config"]["slack"]["appToken"],
                    SLACK_APP
                );
                assert_eq!(
                    persisted["agents"][0]["config"]["slack"]["allowDirectMessages"],
                    false
                );
                assert_eq!(
                    persisted["agents"][0]["config"]["discord"]["botToken"],
                    DISCORD_BOT
                );
                assert_eq!(
                    persisted["agents"][0]["config"]["discord"]["allowedUsers"],
                    json!(["111", "112"])
                );
                if all {
                    let agent = &persisted["agents"][0]["config"];
                    assert_eq!(agent["telegram"]["respondToReplies"], false);
                    assert_eq!(agent["telegram"]["token"], TELEGRAM_BOT);
                    assert_eq!(agent["matrix"]["formatHtml"], true);
                    assert_eq!(agent["matrix"]["accessToken"], "fixture-matrix");
                    assert_eq!(agent["mattermost"]["respondToMentions"], false);
                    assert_eq!(agent["mattermost"]["token"], "fixture-mattermost");
                    assert_eq!(agent["web"]["attachments"]["enabled"], true);
                    assert_ne!(agent["web"]["enabled"], true);
                }
                if want_whatsapp {
                    assert_eq!(
                        persisted["agents"][0]["config"]["whatsapp"]["respondToOthers"],
                        false
                    );
                    assert!(
                        persisted["agents"][0]["config"]["whatsapp"]
                            .get("authFolder")
                            .is_none()
                    );
                }
                loop {
                    let seen = fixture.requests.lock().await;
                    if (!all
                        || ["telegram_poll", "matrix_sync", "mattermost_auth"]
                            .iter()
                            .all(|expected| seen.iter().any(|(actual, _)| actual == expected)))
                        && (!want_slack
                            || seen.iter().any(|(k, v)| {
                                *k == "slack"
                                    && v["text"] == "hello world"
                                    && v["thread_ts"] == THREAD
                            }) && seen.iter().any(|(k, v)| {
                                *k == "slack_ack" && v["envelope_id"] == "fixture-envelope"
                            }))
                        && (!want_discord
                            || seen
                                .iter()
                                .any(|(k, v)| *k == "discord" && v["content"] == "hello world"))
                        && (!want_whatsapp || seen.iter().any(|(k, _)| *k == "whatsapp_hello"))
                    {
                        assert_eq!(seen.iter().any(|(k, _)| *k == "slack"), want_slack);
                        assert_eq!(seen.iter().any(|(k, _)| *k == "discord"), want_discord);
                        assert_eq!(
                            seen.iter().any(|(k, _)| *k == "whatsapp_hello"),
                            want_whatsapp
                        );
                        assert_eq!(
                            root.join("agents/build/whatsapp/whatsapp.db").is_file(),
                            want_whatsapp
                        );
                        if want_whatsapp {
                            assert_eq!(
                                std::fs::metadata(root.join("agents/build/whatsapp"))
                                    .unwrap()
                                    .permissions()
                                    .mode()
                                    & 0o777,
                                0o700
                            );
                        }
                        if want_slack {
                            assert!(seen.iter().any(|(k, v)| *k == "slack_ack"
                                && v["envelope_id"] == "fixture-envelope"));
                        }
                        if want_discord {
                            assert!(seen.iter().any(|(k, v)| *k == "discord_identify"
                                && v["op"] == 2
                                && v["d"]["token"] == DISCORD_BOT));
                        }
                        break;
                    }
                    drop(seen);
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
                // Authenticated owner API must report transport evidence, not merely
                // enabled flags. The WhatsApp fixture never authenticates, so opening
                // its transport cannot qualify as connected.
                loop {
                    let live: Value = client
                        .get(format!("{workspace_origin}/api/configuration"))
                        .header("cookie", &cookie)
                        .send()
                        .await
                        .unwrap()
                        .json()
                        .await
                        .unwrap();
                    let cards = live["agents"][0]["connectors"].as_array().unwrap();
                    let card = |id: &str| cards.iter().find(|card| card["id"] == id).unwrap();
                    let expected = [
                        ("slack", want_slack),
                        ("discord", want_discord),
                        ("telegram", all),
                        ("matrix", all),
                        ("mattermost", all),
                    ];
                    if expected
                        .iter()
                        .all(|(id, active)| card(id)["connectionVerified"] == *active)
                    {
                        for (id, active) in expected {
                            assert_eq!(card(id)["setupConfigured"], true);
                            assert_eq!(
                                card(id)["liveStatus"]["state"],
                                if active { "connected" } else { "not_running" }
                            );
                            assert_eq!(card(id)["liveStatus"]["observedAt"].is_string(), active);
                        }
                        assert_eq!(card("web")["liveStatus"]["state"], "workspace_available");
                        assert_eq!(card("whatsapp")["connectionVerified"], false);
                        if want_whatsapp {
                            assert_eq!(card("whatsapp")["usesPairing"], true);
                            assert!(["starting", "awaiting_connection"].contains(
                                &card("whatsapp")["liveStatus"]["state"].as_str().unwrap()
                            ));
                        }
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            };
        tokio::select! {
            result = &mut run => panic!("gateway exited early: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(12),verify) => {
                result.unwrap_or_else(|_| panic!("gateway peers not ready, slack={want_slack}, discord={want_discord}, whatsapp={want_whatsapp}"));
            },
        }
        stop_tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), run)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    }
    fixture_server.abort();
}

#[cfg(feature = "platform-sdks")]
#[test]
fn whatsapp_gateway_derives_a_private_store_without_creating_it_during_checks() {
    use soulsteads_messaging::gateway::Gateway;
    use std::{
        fs,
        os::unix::fs::{DirBuilderExt, symlink},
    };
    let private_directory = |path: &Path| fs::DirBuilder::new().mode(0o700).create(path).unwrap();

    let root = tempfile::tempdir().unwrap();
    let state = root.path().canonicalize().unwrap().join("agents");
    private_directory(&state);
    private_directory(&state.join("build"));
    private_directory(&state.join("research"));
    let mut input = json!({
        "stateDir":state,
        "agents":[{"id":"build","config":{"whatsapp":{"enabled":true,"allowedUsers":["12025550101"]}}}],
    });
    let gateway = Gateway::load(input.clone(), &BTreeMap::new()).unwrap();
    let account = state.join("build/whatsapp");
    assert_eq!(
        gateway.agents[0].config["whatsapp"]["authFolder"],
        json!(account)
    );
    assert!(!account.exists());

    input["agents"][0]["config"]["whatsapp"]["authFolder"] = json!(root.path());
    let error = Gateway::load(input.clone(), &BTreeMap::new())
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("do not set whatsapp.authFolder"));
    input["agents"][0]["config"]["whatsapp"]
        .as_object_mut()
        .unwrap()
        .remove("authFolder");

    let other = input["agents"][0]["config"].clone();
    input["agents"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"research","config":other}));
    let error = Gateway::load(input.clone(), &BTreeMap::new())
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("one WhatsApp binding"));
    input["agents"].as_array_mut().unwrap().pop();

    let created =
        soulsteads_messaging::gateway::whatsapp_state(&state.join("build"), true).unwrap();
    assert_eq!(created, account);
    assert_eq!(
        fs::metadata(&account).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let outside = root.path().join("do-not-touch");
    fs::write(&outside, "outside fixture").unwrap();
    for hardlink in [false, true] {
        let database = account.join("whatsapp.db");
        if hardlink {
            fs::hard_link(&outside, &database).unwrap();
        } else {
            symlink(&outside, &database).unwrap();
        }
        assert!(Gateway::load(input.clone(), &BTreeMap::new()).is_err());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "outside fixture");
        fs::remove_file(database).unwrap();
    }
    Gateway::load(input, &BTreeMap::new()).unwrap();
}

#[tokio::test]
async fn enrolled_telegram_live_apply_uses_owner_api_and_preserves_workspace() {
    test_enrolled_telegram_live_apply(false, false).await;
}

#[tokio::test]
async fn enrolled_telegram_polling_exhaustion_preserves_other_connectors() {
    test_enrolled_telegram_live_apply(true, false).await;
}

#[tokio::test]
async fn enrolled_write_only_telegram_rotation_preserves_other_connectors() {
    test_enrolled_telegram_live_apply(false, true).await;
}
async fn test_enrolled_telegram_live_apply(reject_polling: bool, rotate_entry: bool) {
    const NEW: &str = "123:fixture-telegram-new";
    let provider = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = provider.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let fixture = Fixture {
        ws: format!("ws://{addr}"),
        requests: Arc::default(),
        followup: reject_polling.then(|| Arc::new(tokio::sync::Notify::new())),
    };
    let router = Router::new()
        .route(
            &format!("/bot{TELEGRAM_BOT}/getMe"),
            post(telegram_identity),
        )
        .route(
            &format!("/bot{TELEGRAM_BOT}/deleteWebhook"),
            post(|State(f): State<Fixture>| async move {
                f.requests.lock().await.push(("old_delete", Value::Null));
                Json(json!({"ok":true,"result":true}))
            }),
        )
        .route(
            &format!("/bot{TELEGRAM_BOT}/getUpdates"),
            post(
                |State(f): State<Fixture>, Json(body): Json<Value>| async move {
                    f.requests.lock().await.push(("old_poll", body));
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    Json(json!({"ok":true,"result":[]}))
                },
            ),
        )
        .route(&format!("/bot{NEW}/getMe"), post(telegram_identity))
        .route(
            &format!("/bot{NEW}/getWebhookInfo"),
            post(|| async { Json(json!({"ok":true,"result":{"url":""}})) }),
        )
        .route(
            &format!("/bot{NEW}/getUpdates"),
            post(
                move |State(f): State<Fixture>, Json(body): Json<Value>| async move {
                    f.requests.lock().await.push(("new_poll", body));
                    if reject_polling {
                        (StatusCode::UNAUTHORIZED, Json(json!({"ok":false}))).into_response()
                    } else {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                        Json(json!({"ok":true,"result":[]})).into_response()
                    }
                },
            ),
        )
        .route("/api/auth.test", post(slack_identity))
        .route("/api/bots.info", get(slack_bot_info))
        .route("/api/apps.connections.open", post(slack_open))
        .route("/api/chat.postMessage", post(slack_reply))
        .route("/slack", get(slack_ws))
        .with_state(fixture.clone());
    let provider_task = tokio::spawn(async move { axum::serve(provider, router).await.unwrap() });
    let work = tempfile::tempdir().unwrap();
    let root = work.path().canonicalize().unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["agents", "agents/build", "workspace"] {
        let path = root.join(name);
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let reserve = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let workspace_origin = format!("http://{}", reserve.local_addr().unwrap());
    drop(reserve);
    let mut raw = json!({"stateDir":root.join("agents"),"privateWorkspace":{
    "directory":root.join("workspace"),"origin":workspace_origin,"owner":"fixture-owner","browserLogin":true,"agents":["build"],"telegramLiveApply":true,"telegramCredentialWrite":rotate_entry},
    "agents":[{"id":"build","config":{
        "rateLimitSeconds":0,
        "telegram":{"enabled":true,"token":TELEGRAM_BOT,"allowedUsers":["901"]},
        "slack":{"enabled":true,"botToken":SLACK_BOT,"appToken":SLACK_APP,"allowedUsers":["UHUMAN"]},
        "acp":{"command":fixture_path::acp_fixture(),"args":["--echo-prompt"]}
    }}]});
    let mut gateway =
        soulsteads_messaging::gateway::Gateway::load(raw.clone(), &BTreeMap::new()).unwrap();
    let config = gateway.workspace.take().unwrap();
    let mut agent = gateway.agents.pop().unwrap();
    assert_eq!(agent.config["telegram"]["nativeCommands"], true);
    let credentials = GatewaySocketCredentials::resolve(&mut agent.config);
    let mut bridge = Bridge::new_for_gateway(
        agent.config,
        BTreeMap::new(),
        agent.state.join("sessions"),
        agent.home_link,
    )
    .unwrap();
    bridge.bind_workspace_state(&agent.state).unwrap();
    let bridge = Arc::new(bridge);
    let agents = [ServiceAgent {
        id: agent.id.clone(),
        socket_credentials: credentials,
        bridge: bridge.clone(),
        #[cfg(feature = "platform-sdks")]
        matrix_storage: agent.state.join("matrix"),
        #[cfg(feature = "platform-sdks")]
        gateway_state: Some(agent.state),
    }];
    let key =
        soulsteads_messaging::workspace::issue_access_key(&root.join("workspace"), false).unwrap();
    let manifest = root.join("gateway.json");
    std::fs::write(&manifest, raw.to_string()).unwrap();
    std::fs::set_permissions(&manifest, std::fs::Permissions::from_mode(0o600)).unwrap();
    let editor = WorkspaceEditor::open(&manifest, &config, BTreeMap::new(), &raw).unwrap();
    let (stop, stopped) = oneshot::channel();
    let mut service = tokio::spawn(async move {
        serve_agents_until(
            &agents,
            true,
            Some((
                config,
                BTreeMap::from([("build".into(), bridge)]),
                Some(editor),
            )),
            ProviderOrigins {
                fixture: Some(origin),
            },
            async {
                let _ = stopped.await;
                Ok(())
            },
        )
        .await
    });
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let login = format!("{workspace_origin}/login");
    tokio::select! {
        result = &mut service => panic!("Gateway ended before Workspace readiness: {result:?}"),
        result = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if client.get(&login).send().await.is_ok_and(|r|r.status()==StatusCode::OK) { break; }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }) => result.unwrap(),
    }
    let response = client
        .post(&login)
        .header("origin", &workspace_origin)
        .form(&[("access_key", &key)])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let config_url = format!("{workspace_origin}/api/configuration");
    let route = format!("{config_url}/apply-telegram");
    let get = || async {
        client
            .get(&config_url)
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if get().await["agents"][0]["telegramLiveApply"]["pollingVerified"] == true {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("enrolled Telegram must verify polling with the default native menu enabled");
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            if fixture
                .requests
                .lock()
                .await
                .iter()
                .any(|(name, _)| *name == "slack_ack")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let before = get().await;
    let old_revision = before["revision"].as_str().unwrap();
    let request = json!({"agent":"build","revision":old_revision});
    assert_eq!(
        client
            .post(&route)
            .header("origin", &workspace_origin)
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .post(&route)
            .header("origin", "https://other.invalid")
            .header("cookie", &cookie)
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let rotate_route = format!("{config_url}/rotate-telegram");
    if rotate_entry {
        assert_eq!(before["agents"][0]["telegramCredentialWriteAllowed"], true);
        let before_bytes = std::fs::read(&manifest).unwrap();
        let proposed =
            json!({"agent":"build","revision":old_revision,"token":"123:invalid-fixture"});
        assert_eq!(
            client
                .post(&rotate_route)
                .header("origin", &workspace_origin)
                .json(&proposed)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            client
                .post(&rotate_route)
                .header("origin", "https://other.invalid")
                .header("cookie", &cookie)
                .json(&proposed)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let rejected: Value = client
            .post(&rotate_route)
            .header("origin", &workspace_origin)
            .header("cookie", &cookie)
            .json(&proposed)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(rejected["outcome"], "candidate_unverified");
        assert_eq!(std::fs::read(&manifest).unwrap(), before_bytes);
        let invalid = json!({"agent":"build","revision":old_revision,"token":"invalid"});
        assert_eq!(
            client
                .post(&rotate_route)
                .header("origin", &workspace_origin)
                .header("cookie", &cookie)
                .json(&invalid)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        std::fs::write(&manifest, format!("{}\n", raw)).unwrap();
        assert_eq!(
            client
                .post(&rotate_route)
                .header("origin", &workspace_origin)
                .header("cookie", &cookie)
                .json(&proposed)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
    } else {
        raw["agents"][0]["config"]["telegram"]["token"] = NEW.into();
        std::fs::write(&manifest, raw.to_string()).unwrap();
    }
    assert_eq!(
        client
            .post(&route)
            .header("origin", &workspace_origin)
            .header("cookie", &cookie)
            .json(&request)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let saved = std::fs::read(&manifest).unwrap();
    use tokio::io::AsyncWriteExt;
    let binary = fixture_path::acp_fixture().with_file_name(format!(
        "soulsteads-messaging{}",
        std::env::consts::EXE_SUFFIX
    ));
    assert!(
        binary.is_file(),
        "build the Messaging CLI before testing live apply"
    );
    let invoke_cli = || async {
        let mut cli = tokio::process::Command::new(&binary)
            .current_dir(&root)
            .env_clear()
            .args(if rotate_entry {
                [
                    "workspace",
                    "rotate-telegram",
                    "--agent",
                    "build",
                    "--credentials-stdin",
                    "--config",
                ]
            } else {
                [
                    "workspace",
                    "apply-telegram",
                    "--agent",
                    "build",
                    "--access-key-stdin",
                    "--config",
                ]
            })
            .arg(&manifest)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = cli.stdin.take().unwrap();
        if rotate_entry {
            input
                .write_all(json!({"accessKey":key,"token":NEW}).to_string().as_bytes())
                .await
                .unwrap();
        } else {
            input.write_all(key.as_bytes()).await.unwrap();
            input.write_all(b"\n").await.unwrap();
        }
        drop(input);
        cli.wait_with_output().await.unwrap()
    };
    if rotate_entry && std::env::var_os("SOULSTEADS_ROTATION_BROWSER").is_some() {
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/browser-telegram-rotation.mjs");
        let mut browser = tokio::process::Command::new("node")
            .arg(script)
            .arg(&workspace_origin)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .unwrap();
        let mut stdin = browser.stdin.take().unwrap();
        stdin
            .write_all(json!({"accessKey":key,"token":NEW}).to_string().as_bytes())
            .await
            .unwrap();
        drop(stdin);
        let result = tokio::time::timeout(Duration::from_secs(90), browser.wait())
            .await
            .unwrap()
            .unwrap();
        assert!(
            result.success(),
            "Synthetic real-browser credential rotation failed"
        );
    } else {
        let output = invoke_cli().await;
        assert!(
            output.status.success(),
            "CLI failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let outcome: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(outcome["outcome"], "starting");
        assert!(!outcome.to_string().contains(NEW));
    }

    if reject_polling {
        // The replacement passed identity and webhook preflight, but the
        // provider now refuses polling. Advance only the test runtime clock
        // past each real backoff, with real socket I/O between advances.
        for attempt in 1..=10u32 {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if fixture
                        .requests
                        .lock()
                        .await
                        .iter()
                        .filter(|(name, _)| *name == "new_poll")
                        .count()
                        >= attempt as usize
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            // Let the rejected response reach the consumer before advancing.
            tokio::time::sleep(Duration::from_millis(100)).await;
            if attempt < 10 {
                tokio::time::pause();
                tokio::time::advance(
                    Duration::from_secs((1u64 << attempt.min(5)).min(30))
                        + Duration::from_millis(100),
                )
                .await;
                tokio::time::resume();
            }
        }
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let live = get().await;
                let connection = &live["agents"][0]["telegramLiveApply"];
                if connection["degraded"] == true {
                    assert_eq!(connection["pollingVerified"], false);
                    assert_eq!(connection["pending"], false);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
        let current = get().await;
        let cards = current["agents"][0]["connectors"].as_array().unwrap();
        let telegram = cards.iter().find(|card| card["id"] == "telegram").unwrap();
        let slack = cards.iter().find(|card| card["id"] == "slack").unwrap();
        assert_eq!(telegram["setupConfigured"], true);
        assert_eq!(telegram["liveStatus"]["state"], "degraded");
        assert_eq!(telegram["connectionVerified"], false);
        assert_eq!(slack["liveStatus"]["state"], "connected");
        assert_eq!(slack["connectionVerified"], true);
        let refused: Value = client
            .post(&route)
            .header("origin", &workspace_origin)
            .header("cookie", &cookie)
            .json(&json!({"agent":"build","revision":current["revision"]}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(refused["outcome"], "unavailable");
        assert_eq!(refused["connection"]["degraded"], true);
        let cli_refused = invoke_cli().await;
        assert!(!cli_refused.status.success());
        let cli_status: Value = serde_json::from_slice(&cli_refused.stdout).unwrap();
        assert_eq!(cli_status["outcome"], "unavailable");
        assert_eq!(cli_status["connection"]["degraded"], true);
        assert!(!cli_status.to_string().contains(NEW));
        let mut status_cli = tokio::process::Command::new(&binary)
            .current_dir(&root)
            .env_clear()
            .args([
                "workspace",
                "connectors",
                "--access-key-stdin",
                "--json",
                "--config",
            ])
            .arg(&manifest)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = status_cli.stdin.take().unwrap();
        input.write_all(key.as_bytes()).await.unwrap();
        input.write_all(b"\n").await.unwrap();
        drop(input);
        let output = status_cli.wait_with_output().await.unwrap();
        assert!(output.status.success(), "Live connector status CLI failed");
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["source"], "saved_manifest_and_running_workspace");
        let cards = value["agents"][0]["connectors"].as_array().unwrap();
        let row = |id: &str| cards.iter().find(|c| c["id"] == id).unwrap();
        assert_eq!(row("telegram")["liveStatus"]["state"], "degraded");
        assert_eq!(row("telegram")["connectionVerified"], false);
        assert_eq!(row("slack")["liveStatus"]["state"], "connected");
        assert_eq!(row("slack")["connectionVerified"], true);
        let text = String::from_utf8(output.stdout).unwrap();
        for secret in [NEW, SLACK_BOT, SLACK_APP, key.as_str()] {
            assert!(!text.contains(secret));
        }
        assert!(!service.is_finished());
        fixture.followup.as_ref().unwrap().notify_one();
        let followup_result = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                {
                    let seen = fixture.requests.lock().await;
                    if seen.iter().any(|(name, body)| {
                        *name == "slack_followup_ack"
                            && body["envelope_id"] == "fixture-after-failure"
                    }) && seen.iter().any(|(name, body)| {
                        *name == "slack"
                            && body["text"].as_str().is_some_and(|text| {
                                text.contains("Slack still works after Telegram failure")
                            })
                    }) {
                        assert_eq!(
                            seen.iter()
                                .filter(|(name, _)| *name == "slack_connection")
                                .count(),
                            1
                        );
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await;
        assert!(
            followup_result.is_ok(),
            "Slack follow-up not delivered: {:?}",
            fixture
                .requests
                .lock()
                .await
                .iter()
                .map(|(name, body)| (*name, body["text"].as_str(), body["envelope_id"].as_str()))
                .collect::<Vec<_>>()
        );
    } else {
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let live = get().await;
                if live["agents"][0]["telegramLiveApply"]["pollingVerified"] == true
                    && fixture
                        .requests
                        .lock()
                        .await
                        .iter()
                        .any(|(name, _)| *name == "new_poll")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap();
    }
    if rotate_entry {
        let mut expected: Value = serde_json::from_slice(&saved).unwrap();
        expected["agents"][0]["config"]["telegram"]["token"] = NEW.into();
        let persisted: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        assert_eq!(persisted, expected);
        assert!(!get().await.to_string().contains(NEW));
    } else {
        assert_eq!(std::fs::read(&manifest).unwrap(), saved);
    }
    let requests = fixture.requests.lock().await;
    if reject_polling {
        let attempts: Vec<_> = requests
            .iter()
            .filter(|(name, _)| *name == "new_poll")
            .collect();
        assert_eq!(attempts.len(), 10);
        assert!(attempts.iter().all(|(_, body)| body["offset"] == 0));
    }
    assert_eq!(
        requests
            .iter()
            .filter(|(name, _)| *name == "old_delete")
            .count(),
        1
    );
    let first_new = requests
        .iter()
        .position(|(name, _)| *name == "new_poll")
        .unwrap();
    for (name, body) in &*requests {
        if matches!(*name, "old_poll" | "new_poll") {
            assert_eq!(
                body["allowed_updates"],
                json!(["message", "callback_query"])
            );
        }
    }
    assert!(
        requests[first_new..]
            .iter()
            .all(|(name, _)| *name != "old_poll")
    );
    assert_eq!(
        requests
            .iter()
            .filter(|(name, _)| *name == "slack_ack")
            .count(),
        1
    );
    drop(requests);
    assert_eq!(
        client
            .get(format!("{workspace_origin}/api/workspace"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let chat = format!("{workspace_origin}/api/agents/build/chat");
    let current: Value = client
        .get(&chat)
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let turn=client.post(format!("{chat}/turns")).header("cookie",&cookie).header("origin",&workspace_origin)
        .json(&json!({"revision":current["revision"],"text":"Workspace still works after Telegram apply","images":[]})).send().await.unwrap();
    assert_eq!(turn.status(), StatusCode::ACCEPTED);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let state: Value = client
                .get(&chat)
                .header("cookie", &cookie)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if state["turns"]
                .as_array()
                .and_then(|rows| rows.last())
                .is_some_and(|last| last["state"] == "completed")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    assert!(!service.is_finished());
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), service)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    provider_task.abort();
}
