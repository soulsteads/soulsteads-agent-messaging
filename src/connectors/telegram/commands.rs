use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Result, ensure};
use serde_json::{Value, json};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc},
    task::JoinSet,
    time::{Instant, timeout},
};

use crate::{
    connectors::http::{Platform, read_json},
    runtime::BRIDGE_CHAT_COMMANDS,
};

const CACHE_CAPACITY: usize = 256;
const RETRY_AFTER: Duration = Duration::from_secs(30);
const REFRESH_AFTER: Duration = Duration::from_secs(3600);
const REQUEST_BUDGET: Duration = Duration::from_secs(5);
const MENU_CAPACITY: usize = 32;

#[derive(Clone)]
pub(super) struct MenuQueue {
    jobs: mpsc::Sender<(MenuTarget, OwnedSemaphorePermit)>,
    capacity: Arc<Semaphore>,
}

impl MenuQueue {
    pub(super) fn start(platform: Platform, workers: &mut JoinSet<()>) -> Self {
        let (jobs, queue) = mpsc::channel(MENU_CAPACITY);
        workers.spawn(sync_menus(platform, queue));
        Self {
            jobs,
            capacity: Arc::new(Semaphore::new(MENU_CAPACITY)),
        }
    }

    pub(super) fn try_sync(&self, target: MenuTarget) {
        if let Ok(permit) = self.capacity.clone().try_acquire_owned() {
            let _ = self.jobs.try_send((target, permit));
        }
    }

    // The permit covers queued work and the worker's current reconciliation.
    // A channel can be empty while a menu write is still in flight.
    pub(super) fn is_idle(&self) -> bool {
        self.capacity.available_permits() == MENU_CAPACITY
    }
}

// Telegram's menu API takes ISO 639-1, while an update can carry an IETF
// language tag. Use the assigned alpha-2 values from the Library of Congress
// crosswalk (loc.gov/standards/iso639-2/ISO-639-2_utf-8.txt), without mapping
// or truncating a reported tag to another menu scope.
const ISO_639_1: &str = "
aa ab ae af ak am an ar as av ay az ba be bg bi bm bn bo br bs ca ce ch
co cr cs cu cv cy da de dv dz ee el en eo es et eu fa ff fi fj fo fr fy
ga gd gl gn gu gv ha he hi ho hr ht hu hy hz ia id ie ig ii ik io is it
iu ja jv ka kg ki kj kk kl km kn ko kr ks ku kv kw ky la lb lg li ln lo
lt lu lv mg mh mi mk ml mn mr ms mt my na nb nd ne ng nl nn no nr nv ny
oc oj om or os pa pi pl ps pt qu rm rn ro ru rw sa sc sd se sg si sk sl
sm sn so sq sr ss st su sv sw ta te tg th ti tk tl tn to tr ts tt tw ty
ug uk ur uz ve vi vo wa wo xh yi yo za zh zu";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct MenuTarget {
    chat_id: i64,
    language: String,
}

// Call only after normal gateway admission. Require the private chat and the
// language used for the provider's menu, not a guessed default locale.
pub(super) fn private_menu_target(update: &Value, room: &str) -> Option<MenuTarget> {
    let chat = &update["message"]["chat"];
    let id = chat["id"].as_i64()?;
    let language = update["message"]["from"]["language_code"].as_str()?;
    (chat["type"] == "private"
        && id > 0
        && room == id.to_string()
        && ISO_639_1
            .split_ascii_whitespace()
            .any(|code| code == language))
    .then(|| MenuTarget {
        chat_id: id,
        language: language.to_owned(),
    })
}

impl MenuTarget {
    fn queries(&self) -> [Value; 6] {
        let chat = json!({"type": "chat", "chat_id": self.chat_id});
        let private = json!({"type": "all_private_chats"});
        let default = json!({"type": "default"});
        [
            json!({"scope": chat, "language_code": self.language}),
            json!({"scope": chat}),
            json!({"scope": private, "language_code": self.language}),
            json!({"scope": private}),
            json!({"scope": default, "language_code": self.language}),
            json!({"scope": default}),
        ]
    }
}

fn command_list() -> Value {
    Value::Array(
        BRIDGE_CHAT_COMMANDS
            .iter()
            .map(|(name, description)| json!({"command": name, "description": description}))
            .collect(),
    )
}

async fn menu_request(client: &reqwest::Client, url: &str, body: &Value) -> Result<Value> {
    let response = client
        .post(url)
        .json(body)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Telegram menu request failed"))?;
    let status = response.status();
    let reply = read_json(response).await?;
    ensure!(
        status.is_success() && reply["ok"] == true,
        "Telegram did not acknowledge menu request"
    );
    Ok(reply["result"].clone())
}

async fn read_commands(client: &reqwest::Client, url: &str, query: &Value) -> Result<Value> {
    let commands = menu_request(client, url, query).await?;
    ensure!(commands.is_array(), "unexpected Telegram command list");
    Ok(commands)
}

async fn reconcile(platform: &Platform, target: &MenuTarget, commands: &Value) -> Result<()> {
    let client = platform.client()?;
    let read_url = platform.url("getMyCommands")?;
    let queries = target.queries();
    // Telegram chooses the first configured list; even a narrower empty scope
    // can shadow an inherited list as soon as we write it. Preserve any list.
    for query in &queries {
        if read_commands(&client, &read_url, query).await? != json!([]) {
            return Ok(());
        }
    }
    let exact = queries
        .into_iter()
        .next()
        .expect("chat language scope is first");
    let mut write = exact.clone();
    write["commands"] = commands.clone();
    // Do not automatically resend a registration. A later attempt starts with
    // fresh reads, including after a lost acknowledgment.
    let result = menu_request(&client, &platform.url("setMyCommands")?, &write).await?;
    ensure!(
        result == true,
        "Telegram did not acknowledge command registration"
    );
    let actual = read_commands(&client, &read_url, &exact).await?;
    ensure!(&actual == commands, "Telegram command read-back differed");
    Ok(())
}

async fn sync_menus(
    platform: Platform,
    mut queue: mpsc::Receiver<(MenuTarget, OwnedSemaphorePermit)>,
) {
    let commands = command_list();
    let mut next_sync = HashMap::<MenuTarget, Instant>::new();
    while let Some((target, _permit)) = queue.recv().await {
        let now = Instant::now();
        if next_sync
            .get(&target)
            .is_some_and(|deadline| now < *deadline)
        {
            continue;
        }
        if next_sync.len() >= CACHE_CAPACITY
            && !next_sync.contains_key(&target)
            && let Some(oldest) = next_sync
                .iter()
                .min_by_key(|(_, deadline)| **deadline)
                .map(|(target, _)| target.clone())
        {
            next_sync.remove(&oldest);
        }
        let delay = if matches!(
            timeout(REQUEST_BUDGET, reconcile(&platform, &target, &commands)).await,
            Ok(Ok(()))
        ) {
            REFRESH_AFTER
        } else {
            // Don't log raw transport errors: they can include the bot-token URL.
            RETRY_AFTER
        };
        next_sync.insert(target, Instant::now() + delay);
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
        unacknowledged_read: bool,
    }

    async fn mock_api(
        State(state): State<Arc<Mutex<MenuStub>>>,
        Path(method): Path<String>,
        Json(payload): Json<Value>,
    ) -> Json<Value> {
        let mut state = state.lock().unwrap();
        state.calls.push((method.clone(), payload.clone()));
        Json(match method.as_str() {
            "getMyCommands" if state.unacknowledged_read => json!({"result": []}),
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

    fn menu_target(chat_id: i64) -> MenuTarget {
        MenuTarget {
            chat_id,
            language: "en".into(),
        }
    }

    #[tokio::test]
    async fn menu_worker_stays_busy_after_dequeue_until_provider_reply() {
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let app = Router::new().route(
            "/botfixture/getMyCommands",
            post({
                let started = started.clone();
                let release = release.clone();
                move || {
                    let started = started.clone();
                    let release = release.clone();
                    async move {
                        started.notify_one();
                        release.notified().await;
                        Json(json!({"ok":true,"result":[{"command":"custom","description":"Existing menu"}]}))
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut workers = JoinSet::new();
        let queue = MenuQueue::start(
            Platform::new("telegram", &base, "fixture", "", ""),
            &mut workers,
        );
        assert!(queue.is_idle());
        queue.try_sync(menu_target(42));
        assert!(!queue.is_idle(), "queued work is not idle");
        timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        assert_eq!(queue.jobs.capacity(), MENU_CAPACITY);
        assert!(
            !queue.is_idle(),
            "dequeued work still uses the old credential"
        );
        release.notify_one();
        timeout(Duration::from_secs(2), async {
            while !queue.is_idle() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        drop(queue);
        workers.join_next().await.unwrap().unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn only_writes_the_exact_chat_locale_and_reuses_an_existing_menu() {
        let (platform, stub, server) = fixture().await;
        let commands = command_list();
        let target = menu_target(42);
        reconcile(&platform, &target, &commands).await.unwrap();
        reconcile(&platform, &target, &commands).await.unwrap();
        let queries = [
            json!({"scope":{"type":"chat","chat_id":42},"language_code":"en"}),
            json!({"scope":{"type":"chat","chat_id":42}}),
            json!({"scope":{"type":"all_private_chats"},"language_code":"en"}),
            json!({"scope":{"type":"all_private_chats"}}),
            json!({"scope":{"type":"default"},"language_code":"en"}),
            json!({"scope":{"type":"default"}}),
        ];
        let mut expected: Vec<_> = queries
            .iter()
            .cloned()
            .map(|query| ("getMyCommands".to_owned(), query))
            .collect();
        let mut write = queries[0].clone();
        write["commands"] = commands;
        expected.push(("setMyCommands".to_owned(), write));
        expected.extend([
            ("getMyCommands".to_owned(), queries[0].clone()),
            ("getMyCommands".to_owned(), queries[0].clone()),
        ]);
        assert_eq!(stub.lock().unwrap().calls, expected);
        server.abort();
    }

    #[tokio::test]
    async fn unacknowledged_empty_list_cannot_authorize_registration() {
        let (platform, stub, server) = fixture().await;
        stub.lock().unwrap().unacknowledged_read = true;
        assert!(
            reconcile(&platform, &menu_target(42), &command_list())
                .await
                .is_err()
        );
        assert_eq!(
            stub.lock().unwrap().calls,
            [(
                "getMyCommands".to_owned(),
                json!({"scope":{"type":"chat","chat_id":42},"language_code":"en"})
            )]
        );
        server.abort();
    }

    #[tokio::test]
    async fn rejected_registration_does_not_stop_worker_or_cause_retry_storm() {
        let (platform, stub, server) = fixture().await;
        stub.lock().unwrap().reject_write = true;
        let mut workers = JoinSet::new();
        let queue = MenuQueue::start(platform, &mut workers);
        for chat in [42, 42, 43] {
            queue.try_sync(menu_target(chat));
        }
        drop(queue);
        workers.join_next().await.unwrap().unwrap();
        let state = stub.lock().unwrap();
        assert!(state.registered.is_none());
        assert_eq!(
            state
                .calls
                .iter()
                .filter(|(method, _)| method == "setMyCommands")
                .map(|(_, payload)| payload["scope"]["chat_id"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            [42, 43]
        );
        assert_eq!(state.calls.len(), 14);
        server.abort();
    }

    #[test]
    fn admitted_private_chat_must_match_and_have_a_supported_language() {
        for (kind, room, language, expected) in [
            ("private", "42", "en", Some(menu_target(42))),
            (
                "private",
                "42",
                "zh",
                Some(MenuTarget {
                    chat_id: 42,
                    language: "zh".into(),
                }),
            ),
            ("private", "43", "en", None),
            ("group", "42", "en", None),
            ("private", "42", "pt-BR", None),
            ("private", "42", "EN", None),
            ("private", "42", "zz", None),
            ("private", "42", "", None),
        ] {
            assert_eq!(
                private_menu_target(
                    &json!({"message":{"chat":{"type":kind,"id":42},"from":{"language_code":language}}}),
                    room
                ),
                expected
            );
        }
        assert_eq!(
            private_menu_target(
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
        assert_eq!(
            names,
            ["help", "status", "backend", "bridge_config", "model"]
        );
    }
}
