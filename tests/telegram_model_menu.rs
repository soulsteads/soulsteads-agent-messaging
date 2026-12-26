//! Telegram model choices through the real Bot API polling and ACP paths.
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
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

const USER: i64 = 42;
const BOT: i64 = 99;

#[path = "support/native_model.rs"]
mod native_model;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Normal,
    ClaudeResolved,
    ClaudeDifferentReadback,
    ClaudeNoReadback,
    Disabled,
    BackendRejected,
    EditRefused,
    EditUnknown,
    WrongReceipt,
    Superseded,
    NativeClosed,
    ClosedBackend,
}

struct Peer {
    case: Case,
    state: Mutex<StateData>,
    changed: Notify,
}

#[derive(Default)]
struct StateData {
    pending: VecDeque<Value>,
    calls: Vec<(String, Value)>,
}

async fn bot_api(
    State(peer): State<Arc<Peer>>,
    Path(method): Path<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    if method == "getUpdates" {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let mut peer_state = peer.state.lock().await;
    peer_state.calls.push((method.clone(), body.clone()));
    if method == "editMessageText" {
        let rejected = match peer.case {
            Case::EditRefused => Some((
                StatusCode::BAD_REQUEST,
                "Bad Request: message can't be edited",
            )),
            Case::EditUnknown => Some((StatusCode::BAD_GATEWAY, "upstream lost acknowledgement")),
            _ => None,
        };
        if let Some((status, reason)) = rejected {
            drop(peer_state);
            peer.changed.notify_waiters();
            return (
                status,
                Json(json!({"ok":false,"error_code":status.as_u16(),"description":reason})),
            );
        }
    }
    let mut result = match method.as_str() {
        "getMe" => json!({"id":BOT,"is_bot":true,"username":"fixture_bot"}),
        "deleteWebhook" | "setMyCommands" | "answerCallbackQuery" | "sendChatAction" => json!(true),
        "getMyCommands" => json!([]),
        "getUpdates" => json!(peer_state.pending.drain(..).collect::<Vec<_>>()),
        "sendMessage" | "editMessageReplyMarkup" | "editMessageText" => json!({
            "message_id": if method == "sendMessage" { 1000 + peer_state.calls.len() } else { body["message_id"].as_u64().unwrap() as usize },
            "chat":{"id":body["chat_id"].as_i64().or_else(||body["chat_id"].as_str()?.parse::<i64>().ok()),"type":"private"},
            "from":{"id":BOT,"is_bot":true}, "date":1700000000,
            "text":body["text"], "reply_markup":body["reply_markup"]
        }),
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                Json(
                    json!({"ok":false,"error_code":400,"description":"unexpected local fixture request"}),
                ),
            );
        }
    };
    if method == "sendMessage" {
        peer_state.calls.push(("sent".into(), result.clone()));
        if peer.case == Case::WrongReceipt && body["reply_markup"].is_object() {
            result["message_id"] = json!(777);
            result["text"] = json!("Unrelated reply from this bot");
            result.as_object_mut().unwrap().remove("reply_markup");
        }
    }
    drop(peer_state);
    peer.changed.notify_waiters();
    (StatusCode::OK, Json(json!({"ok":true,"result":result})))
}

impl Peer {
    async fn enqueue(&self, event: Value) {
        self.state.lock().await.pending.push_back(event);
    }

    async fn wait_for(
        &self,
        what: &str,
        predicate: impl Fn(&str, &Value) -> bool,
    ) -> Result<Value> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if let Some((_, value)) = self
                    .state
                    .lock()
                    .await
                    .calls
                    .iter()
                    .find(|(method, value)| predicate(method, value))
                {
                    return value.clone();
                }
                changed.await;
            }
        })
        .await
        .with_context(|| format!("timed out waiting for {what}"))
    }
}

fn message(id: i64, text: &str) -> Value {
    json!({"update_id":id,"message":{"message_id":id,"chat":{"id":USER,"type":"private"},
        "from":{"id":USER,"is_bot":false,"language_code":"en"},"text":text}})
}

fn callback(id: i64, actor: i64, prompt: &Value, data: &str) -> Value {
    json!({"update_id":id,"callback_query":{"id":format!("fixture-click-{id}"),
        "from":{"id":actor,"is_bot":false},"message":prompt,"data":data}})
}

#[tokio::test]
async fn private_telegram_model_buttons_select_the_advertised_model_once() -> Result<()> {
    check_model_menu(Case::Normal).await
}

#[tokio::test]
async fn claude_model_buttons_show_observed_model_but_select_the_native_alias() -> Result<()> {
    check_model_menu(Case::ClaudeResolved).await
}

#[tokio::test]
async fn claude_model_receipt_uses_setter_model_instead_of_catalog_suggestion() -> Result<()> {
    check_model_menu(Case::ClaudeDifferentReadback).await
}

#[tokio::test]
async fn claude_model_receipt_does_not_claim_an_unconfirmed_model_id() -> Result<()> {
    check_model_menu(Case::ClaudeNoReadback).await
}

#[tokio::test]
async fn native_menu_opt_out_preserves_text_only_model_control() -> Result<()> {
    check_model_menu(Case::Disabled).await
}

#[tokio::test]
async fn rejected_backend_choice_is_not_reported_as_selected() -> Result<()> {
    check_model_menu(Case::BackendRejected).await
}

#[tokio::test]
async fn bridge_configuration_command_revokes_the_older_picker() -> Result<()> {
    check_model_menu(Case::Superseded).await
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn current_choice_is_not_confirmed_after_backend_exit() -> Result<()> {
    check_model_menu(Case::ClosedBackend).await
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn native_exit_blocks_reopen_and_all_model_commands() -> Result<()> {
    check_model_menu(Case::NativeClosed).await
}

#[tokio::test]
async fn unrelated_bot_receipt_preserves_text_only_model_fallback() -> Result<()> {
    check_model_menu(Case::WrongReceipt).await
}

#[tokio::test]
async fn definite_edit_refusal_delivers_the_unconfirmed_outcome_without_retrying_the_setter()
-> Result<()> {
    check_model_menu(Case::EditRefused).await
}

#[tokio::test]
async fn uncertain_edit_does_not_send_a_second_outcome_or_retry_the_setter() -> Result<()> {
    check_model_menu(Case::EditUnknown).await
}

async fn check_model_menu(case: Case) -> Result<()> {
    let claude = matches!(
        case,
        Case::ClaudeResolved | Case::ClaudeDifferentReadback | Case::ClaudeNoReadback
    );
    let reject = matches!(
        case,
        Case::BackendRejected | Case::EditRefused | Case::EditUnknown
    );
    let root = tempfile::tempdir()?;
    let audit = root.path().join("acp.jsonl");
    let mut settings = json!({
        "rateLimitSeconds":0, "sessionStorePath":root.path().join("store.json"),
        "acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"agentHome":root.path(),"args":[],
            "env":{"ACP_FIXTURE_RPC_AUDIT":audit,"ACP_FIXTURE_PID_AUDIT":root.path().join("acp.pid"),
              "ACP_FIXTURE_CONFIG_OPTIONS":json!([{"id":"backend-model","category":"model","currentValue":"one",
                "options":[{"name":"Fixture provider","options":[{"value":"one","name":"Model One"},{"value":"two","name":"Model Two"}]}]}]).to_string()}},
        "telegram":{"enabled":true,"allowedUsers":[USER.to_string(),"43"]}
    });
    if case == Case::Disabled {
        settings["telegram"]["nativeCommands"] = json!(false);
    }
    if case == Case::NativeClosed {
        settings["acp"] = native_model::backend(root.path());
    }
    if claude {
        settings["acp"] = json!({"defaultBackend":"claude","agentHome":root.path(),"backends":{"claude":{
            "command":env!("CARGO_BIN_EXE_claude-acp-rust"),"args":[],"env":{
                "CLAUDE_CODE_EXECUTABLE":env!("CARGO_BIN_EXE_acp-fixture"),
                "CLAUDE_CONFIG_DIR":root.path().join("claude"),"ACP_CLAUDE_FIXTURE":"1","CLAUDE_FIXTURE_AUDIT":audit,
                "CLAUDE_FIXTURE_ACTIVE_MODEL":"claude-sonnet-4-6"
            }
        }}});
        let readback = match case {
            Case::ClaudeDifferentReadback => Some("claude-sonnet-5-7"),
            Case::ClaudeNoReadback => Some(""),
            _ => None,
        };
        if let Some(readback) = readback {
            settings["acp"]["backends"]["claude"]["env"]["CLAUDE_FIXTURE_SET_MODEL_READBACK"] =
                json!(readback);
        }
    }
    if reject {
        settings["acp"]["env"]["ACP_FIXTURE_REJECT_MODEL"] = json!("two");
        let mut catalog: Value = serde_json::from_str(
            settings["acp"]["env"]["ACP_FIXTURE_CONFIG_OPTIONS"]
                .as_str()
                .unwrap(),
        )?;
        catalog[0]["id"] = json!("model");
        settings["acp"]["env"]["ACP_FIXTURE_CONFIG_OPTIONS"] = json!(catalog.to_string());
    }
    let config = config::load(&settings.to_string(), &BTreeMap::new())?;
    let bridge = Arc::new(Bridge::new(
        config,
        BTreeMap::new(),
        root.path().join("sessions"),
    )?);
    let peer = Arc::new(Peer {
        case,
        state: Mutex::new(StateData::default()),
        changed: Notify::new(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/botfixture/{method}", post(bot_api))
                .with_state(peer.clone()),
        )
        .into_future(),
    );
    let (stop, receiver) = watch::channel(false);
    let client = tokio::spawn(
        Platform::new("telegram", &address, "fixture", "", "").run(bridge.clone(), receiver),
    );
    let exercise: Result<()> = async {
        peer.enqueue(message(1, "/model")).await;
        let prompt = peer
            .wait_for("model reply", |method, value| {
                method == "sent"
                    && value["text"]
                        .as_str()
                        .is_some_and(|text| text.contains("Current model"))
            })
            .await?;
        if case == Case::Disabled {
            assert!(prompt["reply_markup"].is_null());
            assert!(prompt["text"].as_str().unwrap().contains("/model two"));
            let calls = peer.state.lock().await;
            assert!(
                calls
                    .calls
                    .iter()
                    .filter(|(m, _)| m == "getUpdates")
                    .all(|(_, b)| b["allowed_updates"] == json!(["message"]))
            );
            return Ok(());
        }
        let rows = prompt["reply_markup"]["inline_keyboard"]
            .as_array()
            .context("/model returned text, not a native inline keyboard")?;
        let buttons: Vec<_> = rows
            .iter()
            .flat_map(|row| row.as_array().into_iter().flatten())
            .collect();
        if claude {
            assert_eq!(
                buttons
                    .iter()
                    .map(|b| b["text"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                vec![
                    "✓ Default (recommended)",
                    "Sonnet · claude-sonnet-5-6",
                    "Haiku",
                    "Custom"
                ]
            );
            assert!(
                prompt["text"]
                    .as_str()
                    .unwrap()
                    .starts_with("Current model: Default (recommended)\n")
            );
            peer.enqueue(message(2, "Probe current model")).await;
            peer.wait_for("settled Claude reply", |m, b| {
                m == "sent" && b["text"] == "native reply"
            })
            .await?;

            let current_sonnet = match case {
                Case::ClaudeDifferentReadback => "Sonnet · claude-sonnet-5-7",
                Case::ClaudeNoReadback => "Sonnet",
                _ => "Sonnet · claude-sonnet-5-6",
            };
            let selected_sonnet = format!("Model selected for this chat: {current_sonnet}.");
            let mut after = prompt["message_id"].as_u64().context("initial menu ID")?;
            for (open, click, row, outcome) in [
                (
                    3,
                    4,
                    0,
                    "Current model: Default (recommended) · claude-sonnet-4-6.",
                ),
                (5, 6, 1, selected_sonnet.as_str()),
            ] {
                peer.enqueue(message(open, "/model")).await;
                let observed = peer
                    .wait_for("next Claude menu", |m, b| {
                        m == "sent"
                            && b["reply_markup"].is_object()
                            && b["message_id"].as_u64().is_some_and(|id| id > after)
                    })
                    .await?;
                assert!(
                    observed["text"]
                        .as_str()
                        .unwrap()
                        .starts_with("Current model: Default (recommended) · claude-sonnet-4-6\n")
                );
                assert_eq!(
                    observed["reply_markup"]["inline_keyboard"][0][0]["text"],
                    "✓ Default (recommended) · claude-sonnet-4-6"
                );
                let handle = observed["reply_markup"]["inline_keyboard"][row][0]["callback_data"]
                    .as_str()
                    .context("Claude callback")?;
                assert!(handle.len() <= 64 && !handle.contains("sonnet"));
                peer.enqueue(callback(click, USER, &observed, handle)).await;
                let edit = peer
                    .wait_for("Claude model outcome", |m, b| {
                        m == "editMessageText" && b["message_id"] == observed["message_id"]
                    })
                    .await?;
                assert_eq!(edit["text"], outcome);
                after = observed["message_id"]
                    .as_u64()
                    .context("observed menu ID")?;
            }
            peer.enqueue(message(7, "/model")).await;
            let reopened = peer
                .wait_for("Claude model readback", |m, b| {
                    m == "sent"
                        && b["text"].as_str().is_some_and(|s| {
                            s.starts_with(&format!("Current model: {current_sonnet}\n"))
                        })
                })
                .await?;
            assert_eq!(
                reopened["reply_markup"]["inline_keyboard"][1][0]["text"],
                format!("✓ {current_sonnet}")
            );
            return Ok(());
        }
        let (marked, alternative, typed) = if case == Case::NativeClosed {
            ("✓ fake", "alt", "/model fixture/alt")
        } else {
            ("✓ Model One", "Model Two", "/model two")
        };
        assert!(buttons.iter().any(|b| b["text"] == marked));
        let data = buttons
            .iter()
            .find(|b| b["text"] == alternative)
            .and_then(|b| b["callback_data"].as_str())
            .context("missing native model choice")?;
        assert!(data.len() <= 64 && !data.contains("two"));
        peer.wait_for("callback subscription", |method, value| {
            method == "getUpdates"
                && value["allowed_updates"]
                    .as_array()
                    .is_some_and(|types| types.iter().any(|kind| kind == "callback_query"))
        })
        .await?;
        if case == Case::WrongReceipt {
            let fallback = peer
                .wait_for("ordinary model list after an unrelated receipt", |m, b| {
                    m == "sent"
                        && b["reply_markup"].is_null()
                        && b["text"].as_str().is_some_and(|t| t.contains("/model two"))
                })
                .await?;
            assert_eq!(fallback["chat"]["id"], USER);
            return Ok(());
        }
        if case == Case::Superseded {
            peer.enqueue(message(2, "/bridge_config")).await;
            peer.wait_for("new configuration menu", |m, b| {
                m == "sent"
                    && b["text"]
                        .as_str()
                        .is_some_and(|t| t.contains("Messaging backend configuration"))
            })
            .await?;
            peer.enqueue(callback(3, USER, &prompt, data)).await;
            peer.wait_for("superseded click acknowledged", |m, b| {
                m == "answerCallbackQuery" && b["callback_query_id"] == "fixture-click-3"
            })
            .await?;
            let edit = tokio::time::timeout(
                Duration::from_millis(550),
                peer.wait_for("unexpected edit from a superseded menu", |m, _| {
                    m == "editMessageText"
                }),
            )
            .await;
            ensure!(
                edit.is_err(),
                "superseded menu still produced a model outcome: {edit:?}"
            );
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        if case == Case::ClosedBackend {
            let pid: u32 = std::fs::read_to_string(root.path().join("acp.pid"))?.parse()?;
            let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
            assert_eq!(
                proc.join("exe").canonicalize()?,
                std::path::Path::new(env!("CARGO_BIN_EXE_acp-fixture")).canonicalize()?
            );
            ensure!(
                tokio::process::Command::new("kill")
                    .arg("-TERM")
                    .arg(pid.to_string())
                    .status()
                    .await?
                    .success(),
                "could not close the owned ACP test fixture"
            );
            tokio::time::timeout(Duration::from_secs(5), async {
                // The client still owns an exited child until shutdown reaps it.
                while proc.join("exe").exists() {
                    tokio::time::sleep(Duration::from_millis(15)).await;
                }
            })
            .await
            .context("owned fixture did not exit")?;
        }
        if matches!(case, Case::ClosedBackend | Case::NativeClosed) {
            if case == Case::NativeClosed {
                native_model::disconnect(root.path()).await?;
            }
            let current = buttons.iter().find(|b| b["text"] == marked).unwrap()["callback_data"]
                .as_str()
                .unwrap();
            peer.enqueue(callback(2, USER, &prompt, current)).await;
            let notice = peer
                .wait_for("truthful outcome when the backend exited", |m, _| {
                    m == "editMessageText"
                })
                .await?;
            assert_eq!(
                notice["text"],
                "Model menu is no longer active. Open /model again."
            );
            let mut last_sent = prompt["message_id"].as_u64().context("menu message ID")?;
            for (id, command) in [(3, "/model"), (4, "/models"), (5, typed)] {
                peer.enqueue(message(id, command)).await;
                let reply = peer
                    .wait_for("new private model response after backend exit", |m, b| {
                        m == "sent" && b["message_id"].as_u64().is_some_and(|id| id > last_sent)
                    })
                    .await
                    .with_context(|| format!("no response to {command}"))?;
                assert_eq!(reply["chat"]["id"], USER);
                assert_eq!(
                    reply["text"], "Model settings are unavailable for the active backend session.",
                    "{command} reported cached model settings"
                );
                assert!(reply["reply_markup"].is_null());
                last_sent = reply["message_id"].as_u64().context("model response ID")?;
            }
            return Ok(());
        }
        // A different allowed actor and a different original message cannot consume the menu.
        let mut wrong_prompt = prompt.clone();
        wrong_prompt["message_id"] = json!(333);
        let mut wrong_bot = prompt.clone();
        wrong_bot["from"]["id"] = json!(98);
        let mut wrong_topic = prompt.clone();
        wrong_topic["is_topic_message"] = json!(true);
        wrong_topic["message_thread_id"] = json!(12);
        let mut inaccessible = prompt.clone();
        inaccessible["date"] = json!(0);
        for (id, actor, message, handle) in [
            (2, 43, &prompt, data),
            (3, USER, &wrong_prompt, data),
            (4, USER, &wrong_bot, data),
            (5, USER, &wrong_topic, data),
            (6, USER, &inaccessible, data),
            (7, USER, &prompt, "sm:invalid"),
        ] {
            peer.enqueue(callback(id, actor, message, handle)).await;
            peer.wait_for("refused click acknowledged", |m, b| {
                m == "answerCallbackQuery"
                    && b["callback_query_id"] == format!("fixture-click-{id}")
            })
            .await?;
            assert!(
                std::fs::read_to_string(&audit)?
                    .lines()
                    .all(|line| !line.contains("session/set_config_option"))
            );
        }
        peer.enqueue(callback(8, USER, &prompt, data)).await;
        let edit = peer
            .wait_for("chosen model outcome", |method, _| {
                method == "editMessageText"
            })
            .await?;
        assert_eq!(edit["chat_id"], USER);
        assert_eq!(edit["message_id"], prompt["message_id"]);
        assert_eq!(edit["reply_markup"]["inline_keyboard"], json!([]));
        assert_eq!(
            edit["text"],
            if reject {
                "Model change not confirmed. Open /model to check."
            } else {
                "Model selected for this chat: Model Two."
            }
        );
        if case == Case::EditRefused {
            let notice = peer
                .wait_for("scoped outcome notice after edit refusal", |m, b| {
                    m == "sendMessage" && b["text"] == edit["text"]
                })
                .await?;
            assert_eq!(notice["chat_id"], USER);
            assert_eq!(
                notice["reply_parameters"]["message_id"],
                prompt["message_id"]
            );
            assert!(notice["reply_markup"].is_null());
        }
        peer.enqueue(callback(9, USER, &prompt, data)).await;
        peer.wait_for("repeat click acknowledged", |m, b| {
            m == "answerCallbackQuery" && b["callback_query_id"] == "fixture-click-9"
        })
        .await?;
        peer.enqueue(message(10, "/model status")).await;
        let model = if reject {
            "Current model: Model One"
        } else {
            "Current model: Model Two"
        };
        peer.wait_for("model readback", |method, value| {
            method == "sent"
                && value["reply_markup"].is_null()
                && value["text"]
                    .as_str()
                    .is_some_and(|text| text.contains(model))
        })
        .await?;
        let outcome_notices = peer
            .state
            .lock()
            .await
            .calls
            .iter()
            .filter(|(m, b)| m == "sendMessage" && b["text"] == edit["text"])
            .count();
        assert_eq!(outcome_notices, usize::from(case == Case::EditRefused));
        Ok(())
    }
    .await;
    let _ = stop.send(true);
    let joined = tokio::time::timeout(Duration::from_secs(5), client).await;
    let closed = bridge.shutdown().await;
    server.abort();
    exercise?;
    joined???;
    if case == Case::NativeClosed {
        let error = closed.expect_err("shutdown must surface the dead backend's interrupt failure");
        ensure!(
            error.chain().any(|cause| cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::ConnectionRefused)),
            "unexpected native shutdown result: {error:#}"
        );
        native_model::assert_reaped(root.path())?;
        return native_model::assert_original_session_unchanged(root.path());
    }
    closed?;
    let audit = std::fs::read_to_string(audit)?;
    let requests = audit
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    if claude {
        let models = requests
            .iter()
            .filter(|row| row["request"]["subtype"] == "set_model")
            .map(|row| &row["request"]["model"])
            .collect::<Vec<_>>();
        assert_eq!(models, [&json!("sonnet")]);
        assert_eq!(
            requests
                .iter()
                .filter(|row| row["type"] == "user")
                .map(|row| &row["message"]["content"][0]["text"])
                .collect::<Vec<_>>(),
            [&json!("Probe current model")]
        );
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if case == Case::ClosedBackend {
        assert_eq!(
            requests
                .iter()
                .filter(|r| r["method"] == "session/new" || r["method"] == "session/load")
                .count(),
            1,
            "reading model settings must not replace the disconnected session"
        );
    }
    let setters: Vec<_> = requests
        .iter()
        .filter(|r| r["method"] == "session/set_config_option")
        .collect();
    let count = usize::from(matches!(
        case,
        Case::Normal | Case::BackendRejected | Case::EditRefused | Case::EditUnknown
    ));
    ensure!(
        setters.len() == count,
        "expected {count} backend model change attempts, got {}",
        setters.len()
    );
    if let Some(change) = setters.first() {
        let option = if reject { "model" } else { "backend-model" };
        assert_eq!(
            change["params"],
            json!({"sessionId":"fixture","configId":option,"value":"two"})
        );
    }
    assert!(!requests.iter().any(|r| r["method"] == "session/prompt"));
    Ok(())
}
