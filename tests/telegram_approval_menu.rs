//! Telegram approval controls through the actual Bot API poller and ACP broker.
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::post,
};
use serde_json::{Value, json};
use soulsteads_messaging::{config, connectors::http::Platform, runtime::Bridge};
use std::{
    collections::{BTreeMap, VecDeque},
    future::IntoFuture,
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, Notify, watch};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Allow,
    Deny,
    WrongReceipt,
    LostReceipt,
    ContradictorySuccess,
    ContradictoryRefusal,
    MissingOriginal,
    MissingFallbackReceipt,
    Disabled,
}

impl Case {
    fn chat(self) -> Value {
        if matches!(self, Self::Deny) || self.deleted_original() {
            json!({"id":-10080,"type":"supergroup"})
        } else {
            json!({"id":8,"type":"private"})
        }
    }

    fn message(self, id: i64, text: &str) -> Value {
        let mut message = json!({"message_id":id,"chat":self.chat(),
            "from":{"id":8,"is_bot":false},"text":text});
        if self != Self::Allow {
            message["is_topic_message"] = json!(true);
            message["message_thread_id"] = json!(123);
        }
        json!({"update_id":id,"message":message})
    }

    fn unconfirmed(self) -> bool {
        matches!(
            self,
            Self::WrongReceipt
                | Self::LostReceipt
                | Self::ContradictorySuccess
                | Self::ContradictoryRefusal
        )
    }

    fn deleted_original(self) -> bool {
        matches!(self, Self::MissingOriginal | Self::MissingFallbackReceipt)
    }
}

#[derive(Default)]
struct PeerState {
    pending: VecDeque<Value>,
    sent: Vec<Value>,
    calls: Vec<(String, Value)>,
}
struct Peer {
    state: Mutex<PeerState>,
    change: Notify,
    case: Case,
}
impl Peer {
    async fn enqueue(&self, update: Value) {
        self.state.lock().await.pending.push_back(update);
    }
    async fn observed<T>(&self, what: &str, read: impl Fn(&PeerState) -> Option<T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let changed = self.change.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if let Some(value) = read(&*self.state.lock().await) {
                    return value;
                }
                changed.await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("expected Telegram {what}"))
    }
    async fn ack(&self, id: i64) -> Value {
        self.observed("callback acknowledgement", |s| {
            s.calls
                .iter()
                .find(|(m, b)| {
                    m == "answerCallbackQuery" && b["callback_query_id"] == format!("approval-{id}")
                })
                .map(|(_, body)| body.clone())
        })
        .await
    }
}
async fn api(
    State(peer): State<Arc<Peer>>,
    Path(method): Path<String>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if method == "getUpdates" {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let mut s = peer.state.lock().await;
    s.calls.push((method.clone(), body.clone()));
    let result = match method.as_str() {
        "getMe" => {
            json!({"id":99,"is_bot":true,"username":"fixture_bot","has_topics_enabled":true})
        }
        "getMyCommands" => json!([]),
        "deleteWebhook"
        | "setMyCommands"
        | "answerCallbackQuery"
        | "editMessageReplyMarkup"
        | "sendChatAction" => json!(true),
        "getUpdates" => json!(s.pending.drain(..).collect::<Vec<_>>()),
        "sendMessage" => {
            let inline = body["reply_markup"].is_object();
            if inline && peer.case.deleted_original() {
                drop(s);
                peer.change.notify_waiters();
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok":false,"error_code":400,"description":"Bad Request: message to be replied not found"
                    })),
                );
            }
            let mut message = json!({"message_id":1000+s.sent.len(),"from":{"id":99,"is_bot":true},
                "chat":peer.case.chat(),"date":1700000000,"text":body["text"]});
            if let Some(topic) = body.get("message_thread_id") {
                message["is_topic_message"] = json!(true);
                message["message_thread_id"] = topic.clone();
            }
            if let Some(markup) = body.get("reply_markup") {
                message["reply_markup"] = markup.clone();
            }
            s.sent.push(message.clone());
            if inline && peer.case == Case::ContradictorySuccess {
                drop(s);
                peer.change.notify_waiters();
                return (
                    StatusCode::OK,
                    Json(json!({"ok":true,"error_code":429,"result":message})),
                );
            }
            if inline && peer.case == Case::ContradictoryRefusal {
                drop(s);
                peer.change.notify_waiters();
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"ok":false,"error_code":400,
                        "description":"Bad Request: message to be replied not found",
                        "result":message})),
                );
            }
            if inline && peer.case == Case::LostReceipt {
                drop(s);
                peer.change.notify_waiters();
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({"ok":false,"error_code":429,"parameters":{"retry_after":0}})),
                );
            }
            if peer.case == Case::MissingFallbackReceipt
                && body["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("/approve "))
            {
                message = json!({});
            }
            if inline && peer.case == Case::WrongReceipt {
                message["text"] = json!("Unrelated bot message");
            }
            message
        }
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(
                    json!({"ok":false,"error_code":400,"description":"Unexpected fixture request"}),
                ),
            );
        }
    };
    drop(s);
    peer.change.notify_waiters();
    (StatusCode::OK, Json(json!({"ok":true,"result":result})))
}

fn tap(id: i64, actor: i64, message: &Value, data: &str) -> Value {
    json!({"update_id":id,"callback_query":{"id":format!("approval-{id}"),
        "from":{"id":actor,"is_bot":false},"message":message,"data":data}})
}
fn audit(path: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}
fn replies(rows: &[Value]) -> Vec<&Value> {
    rows.iter()
        .filter(|x| x["id"] == 900 && x.get("method").is_none())
        .collect()
}

#[tokio::test]
async fn inline_approve_is_bound_to_the_delivered_preview_and_selects_once() {
    exercise(Case::Allow).await;
}
#[tokio::test]
async fn inline_deny_selects_only_the_native_deny_option() {
    exercise(Case::Deny).await;
}
#[tokio::test]
async fn inline_preview_with_wrong_receipt_cannot_authorize_either_ingress() {
    exercise(Case::WrongReceipt).await;
}
#[tokio::test]
async fn inline_preview_with_lost_receipt_does_not_retry_or_authorize_either_ingress() {
    exercise(Case::LostReceipt).await;
}
#[tokio::test]
async fn contradictory_success_does_not_enable_approval() {
    exercise(Case::ContradictorySuccess).await;
}
#[tokio::test]
async fn contradictory_missing_parent_refusal_does_not_send_replacement() {
    exercise(Case::ContradictoryRefusal).await;
}
#[tokio::test]
async fn deleted_original_falls_back_to_one_typed_preview_in_the_same_topic() {
    exercise(Case::MissingOriginal).await;
}
#[tokio::test]
async fn deleted_original_without_confirmed_fallback_does_not_arm_typed_approval() {
    exercise(Case::MissingFallbackReceipt).await;
}
#[tokio::test]
async fn native_menu_opt_out_preserves_typed_approval() {
    exercise(Case::Disabled).await;
}

async fn exercise(case: Case) {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("rpc.jsonl");
    let mut config = json!({"rateLimitSeconds":0,"sessionStorePath":root.path().join("store.json"),
        "acp":{"command":"/usr/bin/python3","args":[concat!(env!("CARGO_MANIFEST_DIR"),"/tests/fixtures/matrix-approval-peer.py")],"env":{"APPROVAL_AUDIT":log}},
        "telegram":{"interactivePermissions":true,"allowedUsers":["8","9"],"threadIsolation":false,"respondToMentions":true}
    });
    if case == Case::Disabled {
        config["telegram"]["nativeCommands"] = json!(false);
    }
    if case.deleted_original() {
        config["acp"]["env"]["APPROVAL_REQUEST"] = json!(
            json!({"toolCall":{
                "toolCallId":"one-operation","kind":"execute","title":"fixture command",
                "rawInput":{"command":"printf approval-fixture '*literal* <b>literal</b>'"}
            }})
            .to_string()
        );
    }
    let config = config::load(&config.to_string(), &BTreeMap::new()).unwrap();
    let bridge =
        Arc::new(Bridge::new(config, BTreeMap::new(), root.path().join("sessions")).unwrap());
    let peer = Arc::new(Peer {
        state: Mutex::new(PeerState::default()),
        change: Notify::new(),
        case,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let platform = Platform::new(
        "telegram",
        &format!("http://{}", listener.local_addr().unwrap()),
        "fixture",
        "",
        "",
    );
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/botfixture/{method}", post(api))
                .with_state(peer.clone()),
        )
        .into_future(),
    );
    let (stop, shutdown) = watch::channel(false);
    let client = tokio::spawn(platform.run(bridge.clone(), shutdown));
    let input = if case == Case::Deny || case.deleted_original() {
        "@fixture_bot work"
    } else {
        "work"
    };
    peer.enqueue(case.message(1, input)).await;
    if case.deleted_original() {
        let attempt = peer
            .observed("inline attempt against deleted parent", |s| {
                s.calls
                    .iter()
                    .find(|(m, b)| m == "sendMessage" && b["reply_markup"].is_object())
                    .map(|(_, b)| b.clone())
            })
            .await;
        assert_eq!(attempt["reply_parameters"]["message_id"], 1);
        assert_eq!(attempt["message_thread_id"], 123);
    }
    let preview = peer
        .observed("preview", |s| {
            s.sent
                .iter()
                .find(|m| m["text"].as_str().is_some_and(|t| t.contains("/approve ")))
                .cloned()
        })
        .await;
    let text = preview["text"].as_str().unwrap();
    assert!(text.contains("printf approval-fixture") && text.contains("/deny "));
    assert_eq!(
        preview["message_thread_id"],
        if case == Case::Allow {
            Value::Null
        } else {
            json!(123)
        }
    );
    let id = text
        .split("/approve ")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    if case == Case::Disabled || case.deleted_original() {
        assert!(preview["reply_markup"].is_null());
        peer.enqueue(case.message(2, &format!("/approve {id}")))
            .await;
        let ack = peer
            .observed("typed decision acknowledgement", |s| {
                s.sent
                    .iter()
                    .find(|m| {
                        m["text"] == "Approval decision recorded."
                            || m["text"] == "No matching pending approval for this request."
                    })
                    .cloned()
            })
            .await;
        assert_eq!(
            ack["text"],
            if case == Case::MissingFallbackReceipt {
                "No matching pending approval for this request."
            } else {
                "Approval decision recorded."
            }
        );
        assert!(
            case != Case::Disabled
                || peer
                    .state
                    .lock()
                    .await
                    .calls
                    .iter()
                    .filter(|(m, _)| m == "getUpdates")
                    .all(|(_, b)| b["allowed_updates"] == json!(["message"]))
        );
    } else {
        let send = peer
            .observed("approval preview send", |s| {
                s.calls
                    .iter()
                    .find(|(method, body)| method == "sendMessage" && body["text"] == text)
                    .map(|(_, body)| body.clone())
            })
            .await;
        assert_eq!(send["chat_id"], case.chat()["id"]);
        assert_eq!(
            send["reply_parameters"],
            json!({"message_id":1,"allow_sending_without_reply":false})
        );
        assert_eq!(send["message_thread_id"], preview["message_thread_id"]);
        let row = &preview["reply_markup"]["inline_keyboard"][0];
        assert_eq!(row[0]["text"], "Approve once");
        assert_eq!(row[1]["text"], "Deny");
        let allow = row[0]["callback_data"].as_str().unwrap();
        let deny = row[1]["callback_data"].as_str().unwrap();
        assert!(allow.len() <= 64 && deny.len() <= 64 && allow != deny);
        if !case.unconfirmed() {
            let mut topic = preview.clone();
            topic["message_thread_id"] = json!(124);
            topic["is_topic_message"] = json!(true);
            let mut wrong_message = preview.clone();
            wrong_message["message_id"] = json!(999);
            let mut wrong_bot = preview.clone();
            wrong_bot["from"]["id"] = json!(98);
            let mut wrong_chat = preview.clone();
            wrong_chat["chat"] = json!({"id":-10081,"type":"supergroup"});
            for (id, actor, source) in [
                (2, 9, &preview),
                (3, 8, &topic),
                (4, 8, &wrong_message),
                (5, 8, &wrong_bot),
                (6, 8, &wrong_chat),
            ] {
                peer.enqueue(tap(id, actor, source, allow)).await;
                assert_ne!(peer.ack(id).await["text"], "Approval decision recorded.");
                assert!(replies(&audit(&log)).is_empty());
            }
        }
        let (chosen, opposite) = if case == Case::Deny {
            (deny, allow)
        } else {
            (allow, deny)
        };
        peer.enqueue(tap(7, 8, &preview, chosen)).await;
        let ack = peer.ack(7).await;
        if case.unconfirmed() {
            assert_ne!(ack["text"], "Approval decision recorded.");
        } else {
            assert_eq!(ack["text"], "Approval decision recorded.");
            let edit = peer
                .observed("keyboard removal", |s| {
                    s.calls
                        .iter()
                        .find(|(m, _)| m == "editMessageReplyMarkup")
                        .map(|(_, b)| b.clone())
                })
                .await;
            assert_eq!(edit["chat_id"], case.chat()["id"]);
            assert_eq!(edit["message_id"], preview["message_id"]);
            assert_eq!(edit["reply_markup"]["inline_keyboard"], json!([]));
            peer.enqueue(tap(8, 8, &preview, opposite)).await;
            assert_ne!(peer.ack(8).await["text"], "Approval decision recorded.");
        }
        peer.enqueue(case.message(9, &format!("/approve {id}")))
            .await;
        let ack = peer
            .observed("typed stale decision acknowledgement", |s| {
                s.sent
                    .iter()
                    .find(|m| {
                        m["text"] == "No matching pending approval for this request."
                            || (case.unconfirmed() && m["text"] == "Approval decision recorded.")
                    })
                    .cloned()
            })
            .await;
        assert_eq!(
            ack["text"],
            "No matching pending approval for this request."
        );
    }
    peer.observed("terminal answer", |s| {
        s.sent
            .iter()
            .find(|m| m["text"] == "reader-progress")
            .cloned()
    })
    .await;
    stop.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), client)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    bridge.shutdown().await.unwrap();
    server.abort();
    let responses = peer.state.lock().await;
    let attempts: Vec<_> = responses
        .calls
        .iter()
        .filter(|(m, b)| {
            m == "sendMessage"
                && b["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("/approve "))
        })
        .map(|(_, body)| body)
        .collect();
    assert_eq!(attempts.len(), if case.deleted_original() { 2 } else { 1 });
    if case.deleted_original() {
        assert!(attempts[0]["reply_markup"].is_object() && attempts[1]["reply_markup"].is_null());
        assert!(attempts[1]["reply_parameters"].is_null());
        assert!(attempts[1]["text"].as_str().unwrap().contains(id));
        assert_eq!(attempts[1]["text"], attempts[0]["text"]);
        assert!(
            attempts[1]["text"]
                .as_str()
                .unwrap()
                .contains("'*literal* <b>literal</b>'")
        );
        assert!(attempts[1]["parse_mode"].is_null());
        assert_eq!(attempts[1]["chat_id"], -10080);
        assert_eq!(attempts[1]["message_thread_id"], 123);
    }
    let rows = audit(&log);
    let actual = replies(&rows);
    assert_eq!(actual.len(), 1);
    assert_eq!(
        actual[0]["result"]["outcome"],
        match case {
            Case::Allow | Case::Disabled | Case::MissingOriginal =>
                json!({"outcome":"selected","optionId":"native-once"}),
            Case::Deny => json!({"outcome":"selected","optionId":"native-deny"}),
            Case::WrongReceipt
            | Case::LostReceipt
            | Case::ContradictorySuccess
            | Case::ContradictoryRefusal
            | Case::MissingFallbackReceipt => json!({"outcome":"cancelled"}),
        }
    );
    assert_eq!(
        rows.iter()
            .filter(|r| r["method"] == "session/prompt")
            .count(),
        1
    );
}
