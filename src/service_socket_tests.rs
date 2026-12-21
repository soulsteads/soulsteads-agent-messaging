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
const THREAD: &str = "1740000000.000001";

#[derive(Clone)]
struct Fixture {
    ws: String,
    requests: Arc<Mutex<Vec<(&'static str, Value)>>>,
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
            while receive(&mut socket).await.is_some() {}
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

#[tokio::test]
async fn slack_and_discord_share_one_authenticated_workspace() {
    let provider = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider_addr = provider.local_addr().unwrap();
    let origin = format!("http://{provider_addr}");
    let fixture = Fixture {
        ws: format!("ws://{provider_addr}"),
        requests: Arc::default(),
    };
    let router = Router::new()
        .route("/api/auth.test", post(slack_identity))
        .route("/api/bots.info", get(slack_bot_info))
        .route("/api/apps.connections.open", post(slack_open))
        .route("/api/chat.postMessage", post(slack_reply))
        .route("/api/v10/users/@me", get(discord_identity))
        .route("/api/v10/gateway/bot", get(discord_gateway))
        .route("/api/v10/channels/200/messages", post(discord_reply))
        .route("/slack", get(slack_ws))
        .route("/", get(discord_ws))
        .with_state(fixture.clone());
    let fixture_server = tokio::spawn(async move { axum::serve(provider, router).await.unwrap() });
    for (want_slack, want_discord) in [(true, false), (false, true), (true, true)] {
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
            socket_credentials: credentials,
            bridge: bridge.clone(),
            #[cfg(feature = "platform-sdks")]
            matrix_storage: agent.state.join("matrix"),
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
                for token in [SLACK_BOT, SLACK_APP, DISCORD_BOT] {
                    assert!(!settings.contains(token));
                }
                let data: Value = serde_json::from_str(&settings).unwrap();
                let cards = data["agents"][0]["connectors"].as_array().unwrap();
                for (id, enabled) in [("slack", want_slack), ("discord", want_discord)] {
                    let card = cards.iter().find(|c| c["id"] == id).unwrap();
                    assert!(card.get("unavailable").is_none());
                    assert_eq!(card["credentialConfigured"], true);
                    assert!(
                        card["fields"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|f| f["key"] == "enabled" && f["value"] == enabled)
                    );
                }
                let mut revision = data["revision"].clone();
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
                loop {
                    let seen = fixture.requests.lock().await;
                    if (!want_slack
                        || seen.iter().any(|(k, v)| {
                            *k == "slack" && v["text"] == "hello world" && v["thread_ts"] == THREAD
                        }) && seen.iter().any(|(k, v)| {
                            *k == "slack_ack" && v["envelope_id"] == "fixture-envelope"
                        }))
                        && (!want_discord
                            || seen
                                .iter()
                                .any(|(k, v)| *k == "discord" && v["content"] == "hello world"))
                    {
                        assert_eq!(seen.iter().any(|(k, _)| *k == "slack"), want_slack);
                        assert_eq!(seen.iter().any(|(k, _)| *k == "discord"), want_discord);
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
            };
        tokio::select! {
            result = &mut run => panic!("gateway exited early: {result:?}"),
            result = tokio::time::timeout(Duration::from_secs(12),verify) => {
                result.unwrap_or_else(|_| panic!("gateway peers not ready, slack={want_slack}, discord={want_discord}"));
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
