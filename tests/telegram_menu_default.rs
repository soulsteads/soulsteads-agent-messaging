//! Telegram menu defaults exercised through the poller and a loopback Bot API.
use axum::{Json, Router, extract::State, routing::post};
use serde_json::{Value, json};
use soulsteads_messaging::{config, connectors::http::Platform, runtime::Bridge};
use std::{collections::BTreeMap, future::IntoFuture, sync::Arc, time::Duration};
use tokio::sync::{Mutex, watch};

const PRIVATE: i64 = 42;
const DENIED: i64 = 43;
const GROUP: i64 = -123;

#[derive(Default)]
struct Peer {
    menu: Vec<Value>,
    localized: Vec<Value>,
    inherited: Option<Value>,
    language: Option<&'static str>,
    requests: Vec<(String, Value)>,
    sent_updates: bool,
}

type Ledger = Arc<Mutex<Peer>>;

fn update(id: i64, chat: i64, kind: &str, actor: i64, text: &str) -> Value {
    json!({"update_id":id,"message":{
        "message_id":id,"chat":{"id":chat,"type":kind},"from":{"id":actor,"is_bot":false,"language_code":"en"},
        "text":text,"entities":[{"type":"bot_command","offset":0,"length":text.len()}]
    }})
}

async fn endpoint(
    State(ledger): State<Ledger>,
    axum::extract::Path(method): axum::extract::Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if method == "getUpdates" {
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let mut peer = ledger.lock().await;
    peer.requests.push((method.clone(), body.clone()));
    let result = match method.as_str() {
        "getMe" => json!({"id":99,"username":"fixture_bot","is_bot":true}),
        "deleteWebhook" => json!(true),
        "getUpdates" if !peer.sent_updates => {
            peer.sent_updates = true;
            let mut private = update(11, PRIVATE, "private", PRIVATE, "/help");
            if let Some(language) = peer.language {
                private["message"]["from"]["language_code"] = json!(language);
            }
            json!([
                private,
                update(12, DENIED, "private", DENIED, "/help"),
                update(13, GROUP, "group", PRIVATE, "/help@fixture_bot")
            ])
        }
        "getUpdates" => json!([]),
        "getMyCommands" if chat_scope(&body) && body["language_code"].is_null() => {
            json!(peer.menu)
        }
        "getMyCommands" if chat_scope(&body) && body["language_code"] == "en" => {
            json!(peer.localized)
        }
        "getMyCommands" if peer.inherited.as_ref().is_some_and(|seed| seed == &body) => {
            json!(operator_commands())
        }
        "getMyCommands" => json!([]),
        "setMyCommands" if body["scope"] == json!({"type":"chat","chat_id":PRIVATE}) => {
            let commands = body["commands"].as_array().unwrap().clone();
            if body["language_code"] == "en" {
                peer.localized = commands;
            } else {
                peer.menu = commands;
            }
            json!(true)
        }
        "sendMessage" => json!({"message_id":90}),
        _ => {
            return Json(
                json!({"ok":false,"error_code":400,"description":"fixture rejected unexpected call"}),
            );
        }
    };
    Json(json!({"ok":true,"result":result}))
}

fn operator_commands() -> Vec<Value> {
    vec![json!({"command":"operator_help","description":"Operator-managed help"})]
}

fn chat_scope(body: &Value) -> bool {
    body["scope"] == json!({"type":"chat","chat_id":PRIVATE})
}

fn menu_scope(body: &Value, language: Option<&str>) -> bool {
    chat_scope(body) && body["language_code"] == json!(language)
}

fn menu_calls(requests: &[(String, Value)]) -> Vec<(&str, &Value)> {
    requests
        .iter()
        .filter(|(method, _)| {
            matches!(
                method.as_str(),
                "getMyCommands" | "setMyCommands" | "deleteMyCommands"
            )
        })
        .map(|(method, body)| (method.as_str(), body))
        .collect()
}

async fn run(mode: Option<bool>, expect_readback: bool, seed: Peer) -> Peer {
    let root = tempfile::tempdir().unwrap();
    let mut source = json!({
        "rateLimitSeconds":0,"sessionStorePath":root.path().join("store.json"),
        "acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],
            "env":{"ACP_FIXTURE_RPC_AUDIT":root.path().join("acp.jsonl")}},
        "telegram":{"enabled":true,"allowedUsers":[PRIVATE.to_string()]}
    });
    if let Some(value) = mode {
        source["telegram"]["nativeCommands"] = json!(value);
    }
    let cfg = config::load(&source.to_string(), &BTreeMap::new()).unwrap();
    let bridge = Arc::new(Bridge::new(cfg, BTreeMap::new(), root.path().join("sessions")).unwrap());
    let ledger = Arc::new(Mutex::new(seed));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/bot123:fixture/{method}", post(endpoint))
        .with_state(ledger.clone());
    let server = tokio::spawn(axum::serve(listener, app).into_future());
    let (stop, receive) = watch::channel(false);
    let task = tokio::spawn(
        Platform::new("telegram", &origin, "123:fixture", "", "").run(bridge, receive),
    );

    // Prove text works and the final update offset advanced, independently of menu success.
    let text_progress = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let state = ledger.lock().await;
            let replies = state
                .requests
                .iter()
                .filter(|(m, _)| m == "sendMessage")
                .count();
            if replies >= 2
                && state
                    .requests
                    .iter()
                    .any(|(m, body)| m == "getUpdates" && body["offset"] == 14)
            {
                break;
            }
            drop(state);
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await;
    if text_progress.is_ok() && expect_readback {
        let language = Some("en");
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if menu_calls(&ledger.lock().await.requests)
                    .into_iter()
                    .filter(|(_, body)| menu_scope(body, language))
                    .count()
                    >= 3
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await;
    } else if text_progress.is_ok() {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    stop.send(true).unwrap();
    let drained = tokio::time::timeout(Duration::from_secs(3), task).await;
    server.abort();
    let _ = server.await;
    drained.expect("poller did not stop").unwrap().unwrap();
    text_progress
        .expect("allowed private and group /help replies and polling offset must be observed");
    assert!(
        !root.path().join("acp.jsonl").exists(),
        "/help must not open a native session"
    );
    let data = std::mem::take(&mut *ledger.lock().await);
    let mut destinations: Vec<_> = data
        .requests
        .iter()
        .filter(|(method, _)| method == "sendMessage")
        .map(|(_, body)| body["chat_id"].as_str().unwrap().to_owned())
        .collect();
    destinations.sort();
    assert_eq!(destinations, [GROUP.to_string(), PRIVATE.to_string()]);
    data
}

fn assert_private_menu(peer: &Peer, language: Option<&str>) {
    let history = menu_calls(&peer.requests);
    let methods: Vec<_> = history
        .iter()
        .filter(|(_, body)| menu_scope(body, language))
        .map(|(method, _)| *method)
        .collect();
    assert_eq!(
        methods,
        ["getMyCommands", "setMyCommands", "getMyCommands"],
        "admitted private chat should get a verified command menu"
    );
    assert!(history.iter().all(|(method, body)| match *method {
        "getMyCommands" => body["scope"]["type"] != "chat" || chat_scope(body),
        "setMyCommands" => menu_scope(body, language),
        _ => false,
    }));
    let effective_menu = if language.is_some() {
        &peer.localized
    } else {
        &peer.menu
    };
    let commands: Vec<_> = effective_menu
        .iter()
        .map(|row| row["command"].as_str().unwrap())
        .collect();
    assert_eq!(
        commands,
        ["help", "status", "backend", "bridge_config", "model"]
    );
}

#[tokio::test]
async fn explicit_enabled_registers_only_for_the_admitted_private_chat() {
    assert_private_menu(&run(Some(true), true, Peer::default()).await, Some("en"));
}

#[tokio::test]
async fn explicit_disabled_keeps_text_help_without_registering_a_menu() {
    assert!(menu_calls(&run(Some(false), false, Peer::default()).await.requests).is_empty());
}

#[tokio::test]
async fn default_registers_only_for_the_admitted_private_chat_with_no_existing_menu() {
    assert_private_menu(&run(None, true, Peer::default()).await, Some("en"));
}

#[tokio::test]
async fn unassigned_language_keeps_text_help_without_menu_requests() {
    let peer = run(
        None,
        false,
        Peer {
            language: Some("zz"),
            ..Peer::default()
        },
    )
    .await;
    let calls = menu_calls(&peer.requests);
    assert!(
        calls.is_empty(),
        "unassigned language triggered menu requests: {calls:?}"
    );
}

#[tokio::test]
async fn default_preserves_an_operator_menu_for_the_exact_locale() {
    let peer = run(
        None,
        false,
        Peer {
            localized: operator_commands(),
            ..Peer::default()
        },
    )
    .await;
    assert!(peer.menu.is_empty());
    assert_eq!(peer.localized, operator_commands());
    assert_eq!(
        menu_calls(&peer.requests),
        [(
            "getMyCommands",
            &json!({"scope":{"type":"chat","chat_id":PRIVATE}, "language_code":"en"})
        )]
    );
}

#[tokio::test]
async fn default_leaves_an_existing_chat_menu_untouched() {
    let peer = run(
        None,
        false,
        Peer {
            menu: operator_commands(),
            ..Peer::default()
        },
    )
    .await;
    assert_eq!(peer.menu, operator_commands());
    assert!(peer.localized.is_empty());
    assert!(menu_calls(&peer.requests).contains(&(
        "getMyCommands",
        &json!({"scope":{"type":"chat","chat_id":PRIVATE}})
    )));
    assert!(
        menu_calls(&peer.requests)
            .iter()
            .all(|(method, _)| *method == "getMyCommands")
    );
}

#[tokio::test]
async fn default_does_not_shadow_inherited_private_or_bot_wide_menus() {
    for inherited in [
        json!({"scope":{"type":"all_private_chats"}}),
        json!({"scope":{"type":"default"}}),
        json!({"scope":{"type":"all_private_chats"},"language_code":"en"}),
        json!({"scope":{"type":"default"},"language_code":"en"}),
    ] {
        let peer = run(
            None,
            false,
            Peer {
                inherited: Some(inherited.clone()),
                ..Peer::default()
            },
        )
        .await;
        assert!(peer.menu.is_empty() && peer.localized.is_empty());
        assert!(menu_calls(&peer.requests).contains(&("getMyCommands", &inherited)));
        assert!(
            menu_calls(&peer.requests)
                .iter()
                .all(|(method, _)| *method == "getMyCommands")
        );
    }
}
