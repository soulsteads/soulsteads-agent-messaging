use std::{collections::HashMap, time::Duration};

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use tokio::{
    sync::mpsc,
    time::{Instant, timeout},
};

use crate::{connectors::http::Platform, runtime::BRIDGE_CHAT_COMMANDS};

const CACHE_CAPACITY: usize = 256;
const RETRY_AFTER: Duration = Duration::from_secs(30);
const REFRESH_AFTER: Duration = Duration::from_secs(3600);
const REQUEST_BUDGET: Duration = Duration::from_secs(5);

// Call only after normal gateway admission. The raw update must confirm the
// admitted room is a private chat, not merely a positive or allowlisted ID.
pub(super) fn private_chat_id(update: &Value, room: &str) -> Option<i64> {
    let chat = &update["message"]["chat"];
    let id = chat["id"].as_i64()?;
    (chat["type"] == "private" && id > 0 && room == id.to_string()).then_some(id)
}

fn command_list() -> Value {
    Value::Array(
        BRIDGE_CHAT_COMMANDS
            .iter()
            .map(|(name, description)| json!({"command": name, "description": description}))
            .collect(),
    )
}

async fn reconcile(platform: &Platform, chat_id: i64, commands: &Value) -> Result<()> {
    let scope = json!({"type": "chat", "chat_id": chat_id});
    let current = platform
        .api("POST", "getMyCommands", json!({"scope": scope}))
        .await?;
    ensure!(current.is_array(), "unexpected Telegram command list");
    if &current != commands {
        let result = platform
            .api(
                "POST",
                "setMyCommands",
                json!({"scope": scope, "commands": commands}),
            )
            .await?;
        ensure!(
            result == true,
            "Telegram did not acknowledge command registration"
        );
        let actual = platform
            .api("POST", "getMyCommands", json!({"scope": scope}))
            .await?;
        ensure!(&actual == commands, "Telegram command read-back differed");
    }
    Ok(())
}

pub(super) async fn sync_menus(platform: Platform, mut queue: mpsc::Receiver<i64>) {
    let commands = command_list();
    let mut next_sync = HashMap::new();
    while let Some(chat_id) = queue.recv().await {
        let now = Instant::now();
        if next_sync
            .get(&chat_id)
            .is_some_and(|deadline| now < *deadline)
        {
            continue;
        }
        if next_sync.len() >= CACHE_CAPACITY
            && !next_sync.contains_key(&chat_id)
            && let Some(oldest) = next_sync
                .iter()
                .min_by_key(|(_, deadline)| **deadline)
                .map(|(id, _)| *id)
        {
            next_sync.remove(&oldest);
        }
        let delay = if matches!(
            timeout(REQUEST_BUDGET, reconcile(&platform, chat_id, &commands)).await,
            Ok(Ok(()))
        ) {
            REFRESH_AFTER
        } else {
            // Don't log raw transport errors: they can include the bot-token URL.
            RETRY_AFTER
        };
        next_sync.insert(chat_id, Instant::now() + delay);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::{Path, State},
        routing::post,
    };
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct MenuStub {
        calls: Vec<(String, Value)>,
        registered: Option<Value>,
        reject_write: bool,
    }

    async fn mock_api(
        State(state): State<Arc<Mutex<MenuStub>>>,
        Path(method): Path<String>,
        Json(payload): Json<Value>,
    ) -> Json<Value> {
        let mut state = state.lock().unwrap();
        state.calls.push((method.clone(), payload.clone()));
        Json(match method.as_str() {
            "getMyCommands" => {
                json!({"ok": true, "result": state.registered.clone().unwrap_or(json!([]))})
            }
            "setMyCommands" if state.reject_write => {
                json!({"ok": false, "error_code": 429, "description": "test rejection"})
            }
            "setMyCommands" => {
                state.registered = Some(payload["commands"].clone());
                json!({"ok": true, "result": true})
            }
            _ => panic!("unexpected Bot API method: {method}"),
        })
    }

    async fn fixture() -> (Platform, Arc<Mutex<MenuStub>>, tokio::task::JoinHandle<()>) {
        let state = Arc::new(Mutex::new(MenuStub::default()));
        let app = Router::new()
            .route("/botfixture/{method}", post(mock_api))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let platform = Platform {
            kind: "telegram".into(),
            base,
            token: "fixture".into(),
            bot: String::new(),
            username: String::new(),
            slack_team: String::new(),
            slack_app_id: None,
        };
        (platform, state, server)
    }

    #[tokio::test]
    async fn publishes_and_verifies_only_the_chat_scope() {
        let (platform, stub, server) = fixture().await;
        let commands = command_list();
        reconcile(&platform, 42, &commands).await.unwrap();
        reconcile(&platform, 42, &commands).await.unwrap();
        let scope = json!({"type": "chat", "chat_id": 42});
        assert_eq!(
            stub.lock().unwrap().calls,
            [
                ("getMyCommands".to_owned(), json!({"scope": scope})),
                (
                    "setMyCommands".to_owned(),
                    json!({"scope": scope, "commands": commands})
                ),
                ("getMyCommands".to_owned(), json!({"scope": scope})),
                ("getMyCommands".to_owned(), json!({"scope": scope})),
            ]
        );
        server.abort();
    }

    #[tokio::test]
    async fn rejected_registration_does_not_stop_worker_or_cause_retry_storm() {
        let (platform, stub, server) = fixture().await;
        stub.lock().unwrap().reject_write = true;
        let (tx, rx) = mpsc::channel(4);
        for chat in [42, 42, 43] {
            tx.try_send(chat).unwrap();
        }
        drop(tx);
        sync_menus(platform, rx).await;
        let state = stub.lock().unwrap();
        assert!(state.registered.is_none());
        assert_eq!(
            state
                .calls
                .iter()
                .map(|(method, payload)| (
                    method.as_str(),
                    payload["scope"]["chat_id"].as_i64().unwrap()
                ))
                .collect::<Vec<_>>(),
            [
                ("getMyCommands", 42),
                ("setMyCommands", 42),
                ("getMyCommands", 43),
                ("setMyCommands", 43),
            ]
        );
        server.abort();
    }

    #[test]
    fn admitted_chat_must_match_private_update() {
        for (kind, room, expected) in [
            ("private", "42", Some(42)),
            ("private", "43", None),
            ("group", "42", None),
        ] {
            assert_eq!(
                private_chat_id(&json!({"message":{"chat":{"type":kind,"id":42}}}), room),
                expected
            );
        }
        assert_eq!(
            private_chat_id(
                &json!({"channel_post":{"chat":{"type":"private","id":42}}}),
                "42"
            ),
            None
        );
    }

    #[test]
    fn native_menu_uses_only_stable_gateway_commands() {
        let actual = command_list();
        let names: Vec<_> = actual
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["command"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["help", "status", "backend", "bridge_config", "model"]);
    }
}
