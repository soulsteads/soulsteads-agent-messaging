use anyhow::{Context, Result};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State, WebSocketUpgrade, ws::Message},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{any, get},
};
use serde_json::{Value, json};
use soulsteads_messaging::{config, connectors::http::Platform, runtime::Bridge};
use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};
use tokio::sync::{Mutex, Semaphore, mpsc, watch};

const APP: &str = "70001";
const BOT: &str = "70002";
const GUILD: &str = "72001";
const PARENT: &str = "71001";
const THREAD: &str = "71002";
const SIBLING: &str = "71003";
const UNLISTED: &str = "71004";
const ACTOR: &str = "74001";
const OTHER: &str = "74002";
const HELP: &str = "73001";
const MODEL: &str = "73002";
const SENT: &str = "18446744073709551612";
const REOPENED: &str = "18446744073709551613";
const SECOND_MEMBER: &str = "18446744073709551615";
const EPOCH: u64 = 1_420_070_400_000;
const WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    uri: String,
    body: Value,
}

#[derive(Clone)]
struct Peer {
    gateway: String,
    dispatches: Arc<Mutex<mpsc::UnboundedReceiver<Value>>>,
    requests: Arc<Mutex<Vec<Recorded>>>,
    allow_ack: Arc<Semaphore>,
}

async fn socket(State(peer): State<Peer>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |mut socket| async move {
        socket.send(Message::Text(json!({"op":10,"d":{"heartbeat_interval":60000}}).to_string().into())).await.unwrap();
        let identify = socket.recv().await.unwrap().unwrap();
        let identify: Value = serde_json::from_str(identify.to_text().unwrap()).unwrap();
        assert_eq!(identify["op"], 2);
        assert_eq!(identify["d"]["token"], "fixture-bot-token");
        socket.send(Message::Text(json!({"op":0,"t":"READY","s":1,"d":{
            "session_id":"model-replay","user":{"id":BOT},"application":{"id":APP}
        }}).to_string().into())).await.unwrap();
        let mut dispatches = peer.dispatches.lock().await;
        loop {
            tokio::select! {
                event = dispatches.recv() => {
                    let Some(event) = event else { break };
                    if socket.send(Message::Text(event.to_string().into())).await.is_err() { break; }
                }
                message = socket.recv() => {
                    match message {
                        Some(Ok(Message::Text(text))) => {
                            let packet: Value = serde_json::from_str(&text).unwrap();
                            if packet["op"] == 1 && socket.send(Message::Text(json!({"op":11}).to_string().into())).await.is_err() { break; }
                        }
                        Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                        _ => {}
                    }
                }
            }
        }
    }).into_response()
}

async fn rest(State(peer): State<Peer>, request: Request) -> Response {
    let has_auth = request.headers().contains_key("authorization");
    let uri = request.uri().to_string();
    let path = request.uri().path().to_owned();
    let method = request.method().to_string();
    let bytes = to_bytes(request.into_body(), 64 * 1024).await.unwrap();
    let body: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    peer.requests.lock().await.push(Recorded {
        method: method.clone(),
        uri: uri.clone(),
        body: body.clone(),
    });
    if path.ends_with("/users/@me") {
        Json(json!({"id":BOT,"username":"fixture"})).into_response()
    } else if path.ends_with("/gateway/bot") {
        Json(json!({"url":peer.gateway})).into_response()
    } else if path.ends_with("/channels/71002/messages")
        || path.ends_with("/channels/71003/messages")
    {
        Json(json!({"id":"75555"})).into_response()
    } else if path.starts_with("/api/v10/interactions/") && path.ends_with("/callback") {
        assert!(
            !has_auth,
            "callback tokens must not carry bot authorization"
        );
        assert_eq!(method, "POST");
        if body["type"] == 6 {
            if path.contains("/pick/") {
                peer.allow_ack.acquire().await.unwrap().forget();
            }
            return StatusCode::NO_CONTENT.into_response();
        }
        if uri.ends_with("?with_response=true") {
            let (id, channel) = if path.contains("/reopen/") {
                (REOPENED, THREAD)
            } else if path.contains("/sibling/") {
                ("18446744073709551614", SIBLING)
            } else if path.contains("/second-member-") {
                (SECOND_MEMBER, THREAD)
            } else {
                (SENT, THREAD)
            };
            let interaction = path.split('/').nth(4).unwrap();
            return Json(json!({"interaction":{"id":interaction,"response_message_id":id,"response_message_ephemeral":true},"resource":{"type":4,"message":{
                "id":id,"channel_id":channel,"flags":64,"author":{"id":BOT},
                "content":body["data"]["content"],"components":body["data"]["components"]
            }}})).into_response();
        }
        StatusCode::NO_CONTENT.into_response()
    } else if path.starts_with("/api/v10/webhooks/") && path.ends_with("/messages/@original") {
        assert!(!has_auth);
        assert_eq!(method, "PATCH");
        Json(json!({"id":SENT,"channel_id":THREAD,"flags":64,"content":body["content"],"components":[]})).into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

fn discord() -> Value {
    json!({"enabled":true,"allowedChannels":[PARENT,THREAD,SIBLING],"allowedUsers":[ACTOR,OTHER],"threadIsolation":true,
        "nativeHelp":{"applicationId":APP,"guildId":GUILD,"commandId":HELP},
        "nativeModel":{"applicationId":APP,"guildId":GUILD,"commandId":MODEL}})
}

fn interaction(serial: u64, token: &str, room: &str, kind: u8) -> Value {
    let published = chrono::Utc::now().timestamp_millis() as u64 - EPOCH;
    let id = ((published << 22) | serial).to_string();
    json!({"op":0,"t":"INTERACTION_CREATE","s":serial+2,"d":{
        "id":id,"type":kind,"application_id":APP,"guild_id":GUILD,"token":token,
        "channel_id":room,"channel":{"id":room,"parent_id":PARENT,"type":11},
        "member":{"user":{"id":ACTOR,"bot":false}},
        "response_url":"http://127.0.0.1:1/never-use"
    }})
}

fn slash(serial: u64, token: &str, room: &str, command: &str, name: &str) -> Value {
    let mut event = interaction(serial, token, room, 2);
    event["d"]["data"] = json!({"type":1,"id":command,"name":name,"guild_id":GUILD});
    event
}

fn click(serial: u64, token: &str, custom: &str, handle: &str, message: &str, room: &str) -> Value {
    let mut event = interaction(serial, token, room, 3);
    event["d"]["message"] = json!({"id":message,"channel_id":room,"flags":64,"author":{"id":BOT}});
    event["d"]["data"] = json!({"component_type":3,"custom_id":custom,"values":[handle]});
    event
}

fn prompt(room: &str, serial: u64, text: &str) -> Value {
    json!({"op":0,"t":"MESSAGE_CREATE","s":serial+2,"d":{
        "id":(76000+serial).to_string(),"channel_id":room,"guild_id":GUILD,
        "author":{"id":ACTOR,"bot":false},"content":format!("<@{BOT}> {text}")
    }})
}

fn audit(path: &Path) -> Vec<Value> {
    match std::fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(err) => panic!("read ACP fixture audit: {err}"),
    }
}

fn count(audit: &[Value], method: &str) -> usize {
    audit.iter().filter(|row| row["method"] == method).count()
}

async fn observed(
    peer: &Peer,
    name: &str,
    matches: impl Fn(&Recorded) -> bool,
) -> Result<Recorded> {
    tokio::time::timeout(WAIT, async {
        loop {
            if let Some(row) = peer
                .requests
                .lock()
                .await
                .iter()
                .find(|r| matches(r))
                .cloned()
            {
                break row;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .with_context(|| format!("missing {name}"))
}

fn picker(row: &Recorded, expected: &str) -> Result<(String, String)> {
    assert_eq!(row.method, "POST");
    assert!(row.uri.ends_with("?with_response=true"), "{}", row.uri);
    assert_eq!(row.body["type"], 4);
    assert_eq!(row.body["data"]["flags"], 64);
    assert_eq!(row.body["data"]["allowed_mentions"]["parse"], json!([]));
    assert!(
        row.body["data"]["content"]
            .as_str()
            .unwrap()
            .contains(expected)
    );
    let components = row.body["data"]["components"]
        .as_array()
        .context("expected picker")?;
    assert_eq!(components.len(), 1);
    assert_eq!(components[0]["type"], 1);
    assert_eq!(components[0]["components"].as_array().unwrap().len(), 1);
    let select = &components[0]["components"][0];
    assert_eq!(select["type"], 3);
    assert_eq!(select["min_values"], 1);
    assert_eq!(select["max_values"], 1);
    let options = select["options"].as_array().unwrap();
    assert_eq!(options.len(), 2);
    let two = &options[1];
    assert!(two["label"].as_str().unwrap().contains("Two"));
    let custom = select["custom_id"].as_str().unwrap();
    let value = two["value"].as_str().unwrap();
    assert!(!custom.is_empty() && custom.len() <= 100);
    assert!(!value.is_empty() && value.len() <= 100 && value != "two");
    Ok((custom.to_owned(), value.to_owned()))
}

#[tokio::test]
async fn discord_native_model_is_private_and_changes_only_the_exact_live_thread_once() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let audit_path = root.path().join("rpc.jsonl");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (send, receive) = mpsc::unbounded_channel();
    let peer = Peer {
        gateway: format!("ws://{addr}/socket"),
        dispatches: Arc::new(Mutex::new(receive)),
        requests: Arc::default(),
        allow_ack: Arc::new(Semaphore::new(0)),
    };
    let settings = config::load(&json!({"rateLimitSeconds":0,"discord":discord(),
        "sessionStorePath":root.path().join("store.json"),
        "acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"agentHome":root.path(),"args":[],"env":{
            "ACP_FIXTURE_RPC_AUDIT":audit_path,"ACP_FIXTURE_CONFIG_OPTIONS":json!([
                {"id":"backend-model","category":"model","currentValue":"one","options":[{"value":"one","name":"One"},{"value":"two","name":"Two"}]}
            ]).to_string()
        }}
    }).to_string(), &BTreeMap::new())?;
    let bridge = Arc::new(Bridge::new(
        settings,
        BTreeMap::new(),
        root.path().join("sessions"),
    )?);
    let routes = Router::new()
        .route("/socket", get(socket))
        .fallback(any(rest))
        .with_state(peer.clone());
    let server = tokio::spawn(async move { axum::serve(listener, routes).await });
    let (stop, stopped) = watch::channel(false);
    let connector = Platform::new(
        "discord",
        &format!("http://{addr}"),
        "fixture-bot-token",
        "",
        "",
    );
    let running = bridge.clone();
    let mut gateway = tokio::spawn(async move { connector.run(running, stopped).await });
    let result: Result<()> = async {
        send.send(slash(1, "native-help", THREAD, HELP, "messaging_help"))?;
        let help = observed(&peer, "provisioned private help", |r| {
            r.uri.ends_with("/native-help/callback")
        })
        .await?;
        assert_eq!(help.body["data"]["flags"], 64);
        assert!(
            help.body["data"]["content"]
                .as_str()
                .unwrap()
                .contains("!model")
        );
        send.send(slash(2, "cold", THREAD, MODEL, "messaging_model"))?;
        let cold = observed(&peer, "private no-live-session reply", |r| {
            r.uri.contains("/cold/callback")
        })
        .await?;
        assert_eq!(cold.body["type"], 4);
        assert_eq!(cold.body["data"]["flags"], 64);
        assert!(
            cold.body["data"]["components"].is_null()
                || cold.body["data"]["components"] == json!([])
        );
        assert!(
            audit(&audit_path).is_empty(),
            "slash command must not launch ACP"
        );

        send.send(prompt(THREAD, 3, "seed exact Discord thread"))?;
        observed(&peer, "real ACP reply in the exact Discord thread", |r| {
            r.uri.ends_with("/channels/71002/messages")
                && r.body["message_reference"]["message_id"] == "76003"
        })
        .await?;
        let before = audit(&audit_path);
        assert_eq!(count(&before, "session/new"), 1);
        assert_eq!(count(&before, "session/prompt"), 1);

        let mut unregistered = slash(4, "wrong-registration", THREAD, MODEL, "messaging_model");
        unregistered["d"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("guild_id");
        send.send(unregistered)?;
        send.send(slash(
            5,
            "parent-fallback",
            UNLISTED,
            MODEL,
            "messaging_model",
        ))?;
        send.send(slash(6, "open", THREAD, MODEL, "messaging_model"))?;
        let menu = observed(&peer, "private model picker with receipt request", |r| {
            r.uri.contains("/open/callback")
        })
        .await?;
        let (custom, handle) = picker(&menu, "Current model: One")?;
        assert_eq!(
            audit(&audit_path),
            before,
            "picker must not prompt, load or set ACP"
        );
        // A second private slash response provides an ingress barrier after the menu.
        send.send(slash(7, "sibling", SIBLING, MODEL, "messaging_model"))?;
        let sibling = observed(&peer, "no parent or sibling session fallback", |r| {
            r.uri.contains("/sibling/callback")
        })
        .await?;
        assert_eq!(sibling.body["data"]["flags"], 64);
        assert!(
            sibling.body["data"]["components"].is_null()
                || sibling.body["data"]["components"] == json!([])
        );
        let mut wrong_actor = click(8, "wrong-actor", &custom, &handle, SENT, THREAD);
        wrong_actor["d"]["member"]["user"]["id"] = json!(OTHER);
        send.send(wrong_actor)?;
        send.send(click(9, "wrong-message", &custom, &handle, "75444", THREAD))?;
        send.send(click(10, "wrong-channel", &custom, &handle, SENT, SIBLING))?;
        let mut wrong_type = click(11, "wrong-type", &custom, &handle, SENT, THREAD);
        wrong_type["d"]["data"]["component_type"] = json!(5);
        send.send(wrong_type)?;
        let mut wrong_count = click(12, "wrong-count", &custom, &handle, SENT, THREAD);
        wrong_count["d"]["data"]["values"] = json!([handle, handle]);
        send.send(wrong_count)?;
        let mut public = click(13, "not-private", &custom, &handle, SENT, THREAD);
        public["d"]["message"]["flags"] = json!(0);
        send.send(public)?;

        let picked = click(14, "pick", &custom, &handle, SENT, THREAD);
        send.send(picked.clone())?;
        let ack = observed(&peer, "component deferral before setting", |r| {
            r.uri.ends_with("/pick/callback")
        })
        .await?;
        assert_eq!(ack.body, json!({"type":6}));
        assert_eq!(
            audit(&audit_path),
            before,
            "setter ran before Discord accepted deferral"
        );
        peer.allow_ack.add_permits(1);
        let confirmed = observed(&peer, "private confirmation edit", |r| {
            r.uri.ends_with("/webhooks/70001/pick/messages/@original")
        })
        .await?;
        assert_eq!(confirmed.method, "PATCH");
        assert!(
            confirmed.body["content"]
                .as_str()
                .unwrap()
                .contains("Model selected for this chat: Two")
        );
        assert_eq!(confirmed.body["components"], json!([]));
        send.send(picked)?;
        send.send(click(15, "fresh-replay", &custom, &handle, SENT, THREAD))?;
        send.send(slash(16, "reopen", THREAD, MODEL, "messaging_model"))?;
        let reopened = observed(&peer, "reopened private picker", |r| {
            r.uri.contains("/reopen/callback")
        })
        .await?;
        let (old_custom, old_handle) = picker(&reopened, "Current model: Two")?;
        let after = audit(&audit_path);
        assert_eq!(count(&after, "session/new"), 1);
        assert_eq!(count(&after, "session/prompt"), 1);
        assert_eq!(count(&after, "session/load"), 0);
        assert_eq!(count(&after, "session/resume"), 0);
        let setters: Vec<_> = after
            .iter()
            .filter(|row| row["method"] == "session/set_config_option")
            .collect();
        assert_eq!(setters.len(), 1);
        assert_eq!(
            setters[0]["params"],
            json!({"sessionId":"fixture","configId":"backend-model","value":"two"})
        );

        // Observing an outgoing callback does not mean the bridge has processed
        // Discord's response yet. Retry a busy opener with a fresh interaction.
        let mut newer = None;
        for serial in 20..28 {
            let token = format!("second-member-{serial}");
            let mut second = slash(serial, &token, THREAD, MODEL, "messaging_model");
            second["d"]["member"]["user"]["id"] = json!(OTHER);
            send.send(second)?;
            let reply = observed(&peer, "second member's private reply", |r| {
                r.uri.contains(&format!("/{token}/callback"))
            })
            .await?;
            if reply.body["data"]["components"].is_array() {
                newer = Some(picker(&reply, "Current model: Two")?);
                break;
            }
        }
        let (new_custom, new_handle) = newer.context("second member's picker never opened")?;
        let mut select_current = click(
            40,
            "settle-newer",
            &new_custom,
            &new_handle,
            SECOND_MEMBER,
            THREAD,
        );
        select_current["d"]["member"]["user"]["id"] = json!(OTHER);
        let settled = observed(&peer, "newer picker settled as current model", |r| {
            r.uri
                .ends_with("/webhooks/70001/settle-newer/messages/@original")
        });
        tokio::pin!(settled);
        let mut replay = tokio::time::interval(Duration::from_millis(25));
        let newer_result = loop {
            tokio::select! {
                reply = &mut settled => break reply?,
                _ = replay.tick() => send.send(select_current.clone())?,
            }
        };
        assert_eq!(newer_result.body["content"], "Current model: Two.");
        assert_eq!(
            audit(&audit_path),
            after,
            "selecting the current model must not call ACP"
        );

        // The newer offer and selection have released the runtime slot. This
        // edit must be for a stale receipt, not temporary lock contention.
        send.send(click(
            41,
            "superseded",
            &old_custom,
            &old_handle,
            REOPENED,
            THREAD,
        ))?;
        let deferred = observed(&peer, "superseded private click acknowledgment", |r| {
            r.uri.ends_with("/superseded/callback")
        })
        .await?;
        assert_eq!(deferred.body, json!({"type":6}));
        let expired = observed(
            &peer,
            "private reopen guidance for superseded picker",
            |r| {
                r.uri
                    .ends_with("/webhooks/70001/superseded/messages/@original")
            },
        )
        .await?;
        assert_eq!(expired.method, "PATCH");
        assert_eq!(expired.body["components"], json!([]));
        assert_eq!(
            expired.body["content"],
            "Model menu is no longer active. Open /messaging_model again."
        );
        assert_eq!(
            audit(&audit_path),
            after,
            "a superseded menu must not call ACP"
        );
        Ok(())
    }
    .await;
    peer.allow_ack.add_permits(2);
    let _ = stop.send(true);
    let stopped = tokio::time::timeout(WAIT, &mut gateway).await;
    if stopped.is_err() {
        gateway.abort();
    }
    let shutdown = bridge.shutdown().await;
    server.abort();
    result?;
    stopped???;
    shutdown?;
    let requests = peer.requests.lock().await;
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.uri.contains("/interactions/") && !r.uri.contains("/second-member-"))
            .count(),
        8,
        "unexpected callback or retry: {requests:?}"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.uri.contains("/webhooks/"))
            .count(),
        3
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.uri.contains("/channels/") && r.uri.ends_with("/messages"))
            .count(),
        1
    );
    assert!(!requests.iter().any(|r| r.uri.contains("/applications/")));
    Ok(())
}

#[test]
fn discord_native_model_requires_canonical_ids_and_an_explicit_channel_allowlist() {
    let env = BTreeMap::from([("DISCORD_BOT_TOKEN".into(), "fixture-bot-token".into())]);
    assert!(config::validate_connector_access(&json!({"discord":discord()}), &env).is_ok());
    let mut no_allowlist = discord();
    let discord_fields = no_allowlist.as_object_mut().unwrap();
    discord_fields.remove("nativeHelp");
    discord_fields.remove("allowedChannels");
    assert!(config::validate_connector_access(&json!({"discord":no_allowlist}), &env).is_err());
    for invalid in [
        json!(73002),
        json!("073002"),
        json!("0"),
        json!("18446744073709551616"),
        Value::Null,
    ] {
        let mut discord = discord();
        discord["nativeModel"]["commandId"] = invalid;
        assert!(config::validate_connector_access(&json!({"discord":discord}), &env).is_err());
    }
}
