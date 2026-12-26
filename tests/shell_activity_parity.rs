//! Compare connector wire payloads from the same native-shell fixtures.
#![cfg(unix)]
#[path = "fixtures/chat_shell.rs"]
mod chat_shell;

use axum::{
    Json, Router,
    extract::{Request, State},
    http::StatusCode,
    routing::any,
};
use serde_json::{Value, json};
use soulsteads_messaging::{
    config,
    connectors::http::{Platform, PlatformSink},
    runtime::{Bridge, Event, Sink},
};
use std::{future::IntoFuture, sync::Arc};
use tokio::sync::Mutex;

type Requests = Arc<Mutex<Vec<Value>>>;

fn is_edit(platform: &str, path: &str, method: &str) -> bool {
    match platform {
        "telegram" => path.ends_with("/editMessageText"),
        "slack" => path.ends_with("/chat.update"),
        _ => matches!(method, "PATCH" | "PUT"),
    }
}
fn edit_endpoint(platform: &str, call: &Value) -> bool {
    is_edit(
        platform,
        call["path"].as_str().unwrap(),
        call["method"].as_str().unwrap(),
    )
}

async fn transport(
    State((platform, requests)): State<(&'static str, Requests)>,
    request: Request,
) -> (StatusCode, Json<Value>) {
    let path = request.uri().path().to_owned();
    let method = request.method().as_str().to_owned();
    if path.ends_with("/typing")
        || path.ends_with("/sendChatAction")
        || path.ends_with("/assistant.threads.setStatus")
    {
        return (StatusCode::OK, Json(json!({"ok":true,"result":true})));
    }
    let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    let mut recorded = requests.lock().await;
    recorded.push(json!({"path":path,"method":method,"body":body}));
    if is_edit(platform, &path, &method)
        && recorded
            .iter()
            .filter(|r| edit_endpoint(platform, r))
            .count()
            == 1
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok":false,"error":"synthetic edit refusal","error_code":400})),
        );
    }
    let reply = match platform {
        "slack" => json!({"ok":true,"ts":"1600000000.000009"}),
        "telegram" => json!({"ok":true, "result":{"message_id":9001}}),
        "discord" => json!({"id":"9001"}),
        _ => json!({"id":"activity-fixture"}),
    };
    (StatusCode::OK, Json(reply))
}

fn wire_text(platform: &str, body: &Value) -> String {
    let key = match platform {
        "mattermost" => "message",
        "discord" => "content",
        _ => "text",
    };
    body[key].as_str().unwrap_or_default().to_owned()
}

#[tokio::test]
async fn grouped_chat_preserves_codex_native_tools_with_a_shell_like_name() {
    for (platform, room, root, trigger) in [
        ("discord", "12345", "12345", "7001"),
        ("telegram", "-1001234", "7002", "7001"),
    ] {
        let requests = Requests::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(any(transport))
            .with_state((platform, requests.clone()));
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let dir = tempfile::tempdir().unwrap();
        let cfg = config::load(&json!({
            "rateLimitSeconds":0, "sessionStorePath":dir.path().join("store.json"),
            "toolMessages":{"showArguments":false,"showCommandPreview":false,"showOutputFor":[]},
            "acp":chat_shell::acp(dir.path(), "codex")
        }).to_string(), &Default::default()).unwrap();
        let bridge = Bridge::new(cfg, Default::default(), dir.path().join("workspace")).unwrap();
        let event = Event {
            platform: platform.into(), room: room.into(), thread: root.into(), id: trigger.into(),
            user: "123".into(), text: "chat-native-tools".into(), direct: false,
            mentioned: true, bot: false, images: vec![], reply_to: None,
        };
        let sink = PlatformSink::new(
            Platform::new(platform, &base, "fixture", "bot", "bridge"),
            event.clone(),
        );
        bridge.handle(event, &sink).await.unwrap();
        bridge.shutdown().await.unwrap();
        let sent = requests.lock().await;
        let (edits, posts): (Vec<_>, Vec<_>) =
            sent.iter().partition(|r| edit_endpoint(platform, r));
        assert_eq!(posts.len(), 2, "{platform}: {sent:?}");
        assert!(wire_text(platform, &posts[1]["body"]).contains("native tools fixture reply"));
        let final_activity = wire_text(platform, &edits.last().unwrap()["body"]);
        // Discord activity uses escaped Markdown; Telegram uses literal
        // text with formatting entities. Both must render the same tool name.
        let native_tool = match platform {
            "discord" => r"exec\_command",
            "telegram" => "exec_command",
            _ => unreachable!(),
        };
        assert_eq!(
            final_activity.matches(native_tool).count(),
            1,
            "{platform}: {final_activity}"
        );
        assert_eq!(final_activity.matches("terminal").count(), 1, "{final_activity}");
        assert!(final_activity.contains("Reading"), "{final_activity}");
        assert!(final_activity.contains("Editing") || final_activity.contains("File change"), "{final_activity}");
        assert!(!sent.iter().any(|row| row.to_string().contains("fixture-private")));
        server.abort();
    }
}

#[tokio::test]
async fn all_http_connectors_group_native_backend_outcomes_and_never_duplicate_on_failed_edit() {
    for (platform, room, root, trigger) in [
        ("mattermost", "channel", "thread-root", "trigger"),
        ("discord", "12345", "12345", "7001"),
        (
            "slack",
            "CFIXTURE",
            "1600000000.000001",
            "1600000000.000005",
        ),
        ("telegram", "-1001234", "7002", "7001"),
    ] {
        let requests = Requests::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(any(transport))
            .with_state((platform, requests.clone()));
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let mut cases = vec![
            ("pi", None, None, false, false),
            ("pi", None, Some(false), false, false),
            ("pi", None, Some(true), false, true),
            ("opencode", None, Some(true), false, true),
            ("codex", None, Some(true), false, true),
            ("claude", None, Some(true), false, true),
        ];
        if platform == "telegram" {
            cases.extend([
                ("opencode", Some(false), None, false, false),
                ("opencode", Some(true), None, false, true),
                ("opencode", Some(true), Some(false), false, false),
                ("pi", None, None, true, true),
                ("opencode", None, None, true, true),
                ("codex", None, None, true, true),
                ("claude", None, None, true, true),
                ("claude", None, Some(false), true, false),
                ("opencode", Some(false), None, true, false),
            ]);
        }
        for (backend, telegram_preview, global_preview, direct, preview) in cases {
            let dir = tempfile::tempdir().unwrap();
            requests.lock().await.clear();
            let mut tools = json!({});
            if let Some(enabled) = telegram_preview {
                tools["showOpenCodeCommandPreview"] = json!(enabled);
            }
            if let Some(enabled) = global_preview {
                tools["showCommandPreview"] = json!(enabled);
            }
            let cfg = config::load(&json!({
                "rateLimitSeconds":0,"toolMessages":tools,"sessionStorePath":dir.path().join("store.json"),
                "acp":chat_shell::acp(dir.path(), backend)
            }).to_string(),&Default::default()).unwrap();
            let bridge =
                Bridge::new(cfg, Default::default(), dir.path().join("workspace")).unwrap();
            let event = Event {
                platform: platform.into(),
                room: if direct { "123" } else { room }.into(),
                thread: root.into(),
                id: trigger.into(),
                user: "123".into(),
                text: chat_shell::PROMPT.into(),
                direct,
                mentioned: true,
                bot: false,
                images: vec![],
                reply_to: None,
            };
            let sink = PlatformSink::new(
                Platform::new(platform, &base, "fixture", "bot", "bridge"),
                event.clone(),
            );
            bridge
                .handle(event, &sink)
                .await
                .unwrap_or_else(|error| panic!("{platform}/{backend}: {error}"));
            bridge.shutdown().await.unwrap();
            let sent = requests.lock().await;
            let (edits, posts): (Vec<_>, Vec<_>) =
                sent.iter().partition(|r| edit_endpoint(platform, r));
            assert_eq!(posts.len(), 2, "{platform}/{backend}: {sent:?}");
            assert!(
                sent.iter()
                    .all(|call| !call["body"].to_string().contains("COMMANDSTD")),
                "omitting showOutputFor must not deliver a separate result on {platform}/{backend}"
            );
            assert!(edits.len() >= 4, "{platform}/{backend}: {sent:?}");
            let initial = &posts[0]["body"];
            let final_post = &posts[1]["body"];
            let last = &edits.last().unwrap()["body"];
            let text = wire_text(platform, last);
            assert!(!text.contains("\n\n"), "{platform}/{backend}: {text}");
            let answer = wire_text(platform, final_post);
            for command in ["cargo test --locked", "false"] {
                assert_eq!(
                    sent.iter()
                        .any(|call| wire_text(platform, &call["body"]).contains(command)),
                    preview,
                    "{platform}/{backend}, private {direct}, Telegram override {telegram_preview:?}, global {global_preview:?}: {command}"
                );
            }
            assert_eq!(
                text.lines()
                    .filter(|line| line.contains("terminal") && line.contains("completed"))
                    .count(),
                1,
                "{platform}/{backend}: {text}"
            );
            assert_eq!(
                text.lines()
                    .filter(|line| line.contains("terminal") && line.contains("failed"))
                    .count(),
                1,
                "{platform}/{backend}: {text}"
            );
            assert_eq!(
                text.matches("outcome unavailable").count(),
                1,
                "{platform}/{backend}: {text}"
            );
            // Each native adapter fixture emits a real structured read call
            // interleaved with shell events. Don't infer that call from Bash.
            assert!(
                text.lines()
                    .any(|line| line.contains("📖 Reading") && line.contains("completed")),
                "{platform}/{backend}: {text}"
            );
            let success = text.find("completed").unwrap();
            let failure = text.find("failed").unwrap();
            if preview {
                assert!(
                    text[success..failure].contains("cargo test --locked")
                        && text[failure..].contains("false"),
                    "{platform}/{backend}: {text}"
                );
            }
            assert!(
                !answer.contains("terminal")
                    && answer.contains(if backend == "opencode" {
                        "reply:chat-shell-activity"
                    } else {
                        "final shell fixture answer"
                    }),
                "{platform}/{backend}: {answer}"
            );
            assert!(
                !sent
                    .iter()
                    .any(|r| r.to_string().contains("fixture-literal-secret")
                        || r.to_string().contains("fixture-private-metadata")
                        || r.to_string().contains("/fixture/private"))
            );
            match platform {
                "mattermost" => {
                    assert!([initial, final_post].iter().all(|r| r["root_id"] == root));
                    assert!(
                        edits
                            .iter()
                            .all(|r| r["path"] == "/api/v4/posts/activity-fixture/patch")
                    );
                }
                "discord" => {
                    assert!(
                        [initial, final_post]
                            .iter()
                            .all(|r| r["message_reference"]["message_id"] == trigger)
                    );
                    assert!(
                        posts
                            .iter()
                            .all(|r| r["path"] == "/api/v10/channels/12345/messages")
                    );
                    assert!(
                        edits
                            .iter()
                            .all(|r| r["path"] == "/api/v10/channels/12345/messages/9001")
                    );
                    assert_eq!(last["allowed_mentions"]["parse"], json!([]));
                }
                "slack" => {
                    assert!([initial, final_post].iter().all(|r| r["thread_ts"] == root));
                    assert!(edits.iter().all(|r| r["body"]["ts"] == "1600000000.000009"));
                    let mut code = last["blocks"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .flat_map(|block| block["elements"].as_array().into_iter().flatten())
                        .flat_map(|section| section["elements"].as_array().into_iter().flatten())
                        .filter(|entry| entry["style"]["code"] == true)
                        .filter_map(|entry| entry["text"].as_str())
                        .collect::<Vec<_>>();
                    code.sort_unstable();
                    if preview {
                        assert_eq!(code, ["cargo test --locked", "false"]);
                    } else {
                        assert!(code.is_empty());
                    }
                }
                "telegram" => {
                    assert!(
                        [initial, final_post]
                            .iter()
                            .all(|r| r["message_thread_id"] == 7002)
                    );
                    assert!(edits.iter().all(|r| r["body"]["message_id"] == 9001));
                    let units: Vec<_> = text.encode_utf16().collect();
                    let mut code = last["entities"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|p| p["type"] == "code")
                        .map(|p| {
                            let start = p["offset"].as_u64().unwrap() as usize;
                            let end = start + p["length"].as_u64().unwrap() as usize;
                            String::from_utf16(&units[start..end]).unwrap()
                        })
                        .collect::<Vec<_>>();
                    if preview {
                        code.sort_unstable();
                        assert_eq!(code, ["cargo test --locked", "false"]);
                    } else {
                        assert!(code.is_empty(), "no hidden-command code entity: {code:?}");
                    }
                }
                _ => unreachable!(),
            }
            if std::env::var_os("SHELL_ACTIVITY_FIXTURE_EVIDENCE").is_some() {
                println!(
                    "SHELL-PARITY {}",
                    json!({"platform":platform,"backend":backend,"activity":last,"final":final_post})
                );
            }
        }
        server.abort();
    }
}

#[tokio::test]
async fn ordinary_command_previews_are_literal_and_opt_out_keeps_status_on_real_wire() {
    for (platform, room, root, trigger) in [
        ("mattermost", "channel", "thread-root", "trigger"),
        ("discord", "12345", "12345", "7001"),
        (
            "slack",
            "CFIXTURE",
            "1600000000.000001",
            "1600000000.000005",
        ),
        ("telegram", "-1001234", "7002", "7001"),
    ] {
        let requests = Requests::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(any(transport))
            .with_state((platform, requests.clone()));
        let server = tokio::spawn(axum::serve(listener, app).into_future());

        let mut cases = vec![(false, Some(true), true), (false, Some(false), false)];
        if platform == "telegram" {
            cases.push((true, None, true));
        }
        for (direct, configured, enabled) in cases {
            requests.lock().await.clear();
            let dir = tempfile::tempdir().unwrap();
            let tools =
                configured.map_or_else(|| json!({}), |value| json!({"showCommandPreview":value}));
            let cfg = config::load(
                &json!({"rateLimitSeconds":0,"toolMessages":tools,"sessionStorePath":dir.path().join("store.json"),"acp":chat_shell::acp(dir.path(), "pi")}).to_string(),
                &Default::default(),
            ).unwrap();
            let bridge =
                Bridge::new(cfg, Default::default(), dir.path().join("workspace")).unwrap();
            let event = Event {
                platform: platform.into(),
                room: if direct { "123" } else { room }.into(),
                thread: root.into(),
                id: trigger.into(),
                user: "123".into(),
                text: "chat-shell-command-preview".into(),
                direct,
                mentioned: true,
                bot: false,
                images: vec![],
                reply_to: None,
            };
            let sink = PlatformSink::new(
                Platform::new(platform, &base, "fixture", "bot", "bridge"),
                event.clone(),
            );
            bridge.handle(event, &sink).await.unwrap();
            bridge.shutdown().await.unwrap();

            let sent = requests.lock().await;
            let all = serde_json::to_string(&*sent).unwrap();
            for marker in ["fixture-hidden-tail", "COMMANDSTD", "fixture-preview-credential"] {
                assert!(!all.contains(marker), "{platform}/{enabled}: {all}");
            }
            let (edits, posts): (Vec<_>, Vec<_>) =
                sent.iter().partition(|r| edit_endpoint(platform, r));
            assert_eq!(posts.len(), 2, "{platform}: {sent:?}");
            assert_eq!(
                wire_text(platform, &posts[1]["body"]),
                "shell command preview fixture answer"
            );
            let last = &edits.last().unwrap()["body"];
            let text = wire_text(platform, last);
            assert_eq!(text.matches("completed").count(), 4, "{platform}: {text}");
            assert!(!text.contains("/bin/bash") && !text.contains("/usr/bin/sh"), "{platform}: {text}");
            for exact in [
                "rustc  --version",
                "uname -a",
                "print-tool",
                "FIXTURE_COLOR=blue rustc --version --api-key=",
            ] {
                assert_eq!(
                    text.matches(exact).count(),
                    usize::from(enabled),
                    "{platform}/{enabled}: {text}"
                );
            }
            assert_eq!(text.contains("redacted"), enabled, "{platform}: {text}");
            match platform {
                "mattermost" if enabled => {
                    assert!(
                        text.contains("```sh\nprint-tool '@channel <b> ˋˋˋ'…\n```"),
                        "{text}"
                    );
                }
                "mattermost" => assert!(!text.contains("@channel")),
                "discord" => assert_eq!(last["allowed_mentions"]["parse"], json!([])),
                "slack" => {
                    assert_eq!(last["mrkdwn"], false);
                    assert_eq!(last["parse"], "none");
                }
                "telegram" => {
                    let entities = last["entities"].as_array().unwrap();
                    assert!(!entities.iter().any(|entity| entity["type"] == "mention"));
                    assert_eq!(
                        entities
                            .iter()
                            .filter(|entity| entity["type"] == "code")
                            .count(),
                        if enabled { 4 } else { 0 }
                    );
                }
                _ => unreachable!(),
            }
            if std::env::var_os("SHELL_ACTIVITY_FIXTURE_EVIDENCE").is_some() {
                println!(
                    "LITERAL-PREVIEW-PARITY {}",
                    json!({"platform":platform,"enabled":enabled,"activity":last})
                );
            }
        }
        server.abort();
    }
}

#[tokio::test]
async fn hidden_command_title_does_not_leak_when_only_selected_output_is_sent() {
    const COMMAND: &str = "cargo test --locked";
    const OUTPUT: &str = "COMMANDSTDOUTSENTINELCOMMANDSTDERRSENTINEL";
    let mut unexpected_titles = Vec::new();
    for (platform, room, root, trigger) in [
        (
            "slack",
            "CFIXTURE",
            "1600000000.000001",
            "1600000000.000005",
        ),
        ("telegram", "-1001234", "7002", "7001"),
    ] {
        let requests = Requests::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(any(transport))
            .with_state((platform, requests.clone()));
        let server = tokio::spawn(axum::serve(listener, app).into_future());

        for (preview, selected) in [(false, true), (true, true), (false, false)] {
            requests.lock().await.clear();
            let dir = tempfile::tempdir().unwrap();
            let mut tools = json!({"showCalls":false,"showCommandPreview":preview});
            if selected {
                // Selection must still use the command-bearing native title.
                tools["showOutputFor"] = json!([COMMAND]);
            }
            let cfg = config::load(
                &json!({
                    "rateLimitSeconds":0,"toolMessages":tools,"sessionStorePath":dir.path().join("store.json"),
                    "acp":chat_shell::acp(dir.path(), "codex")
                }).to_string(),
                &Default::default(),
            ).unwrap();
            let bridge =
                Bridge::new(cfg, Default::default(), dir.path().join("workspace")).unwrap();
            let event = Event {
                platform: platform.into(),
                room: room.into(),
                thread: root.into(),
                id: trigger.into(),
                user: "123".into(),
                text: chat_shell::PROMPT.into(),
                direct: false,
                mentioned: true,
                bot: false,
                images: vec![],
                reply_to: None,
            };
            let sink = PlatformSink::new(
                Platform::new(platform, &base, "fixture", "bot", "bridge"),
                event.clone(),
            );
            bridge.handle(event, &sink).await.unwrap();
            bridge.shutdown().await.unwrap();

            let sent = requests.lock().await;
            assert!(
                sent.iter().all(|req| !edit_endpoint(platform, req)),
                "{sent:?}"
            );
            assert_eq!(sent.len(), 1 + usize::from(selected), "{sent:?}");
            let all = serde_json::to_string(&*sent).unwrap();
            if all.contains(COMMAND) != (selected && preview) {
                unexpected_titles.push(format!("{platform}/{preview}/{selected}: {all}"));
            }
            assert_eq!(all.contains(OUTPUT), selected, "{platform}: {all}");
            assert_eq!(
                wire_text(platform, &sent.last().unwrap()["body"]),
                "final shell fixture answer"
            );
            if selected {
                let body = &sent[0]["body"];
                let heading = if preview { COMMAND } else { "Command" };
                match platform {
                    "slack" => {
                        let label = &body["blocks"][0]["elements"][0]["elements"][0]["text"];
                        if label != &format!("{heading} — output") {
                            unexpected_titles.push(format!("{platform}/{preview}: {label}"));
                        }
                        assert_eq!(
                            body["blocks"][0]["elements"][1]["elements"][0]["text"],
                            OUTPUT
                        );
                    }
                    "telegram" => {
                        let text = wire_text(platform, body);
                        if !text.starts_with(&format!("⚙️ {heading} — output\n")) {
                            unexpected_titles.push(format!("{platform}/{preview}: {text}"));
                        }
                        let pre = body["entities"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|p| p["type"] == "pre")
                            .unwrap();
                        let units: Vec<_> = text.encode_utf16().collect();
                        let start = pre["offset"].as_u64().unwrap() as usize;
                        let end = start + pre["length"].as_u64().unwrap() as usize;
                        assert_eq!(String::from_utf16(&units[start..end]).unwrap(), OUTPUT);
                    }
                    _ => unreachable!(),
                }
            }
            if std::env::var_os("SHELL_ACTIVITY_FIXTURE_EVIDENCE").is_some() {
                println!(
                    "OUTPUT-ONLY-PARITY {}",
                    json!({"platform":platform,"preview":preview,"selected":selected,"wire":&*sent})
                );
            }
        }
        server.abort();
    }
    assert!(unexpected_titles.is_empty(), "{unexpected_titles:#?}");
}

#[tokio::test]
async fn discord_lost_initial_ack_does_not_create_a_second_group() {
    let requests = Requests::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .fallback(any(
            |State(requests): State<Requests>, request: Request| async move {
                requests
                    .lock()
                    .await
                    .push(json!({"method":request.method().as_str(),"path":request.uri().path()}));
                // The peer may have created the message, but omitted its ID.
                Json(json!({}))
            },
        ))
        .with_state(requests.clone());
    let server = tokio::spawn(axum::serve(listener, app).into_future());
    let mut event = Event::web("12345", "");
    event.id = "7001".into();
    let sink = PlatformSink::new(
        Platform::new("discord", &base, "fixture", "bot", "bridge"),
        event,
    );
    for status in ["running", "completed"] {
        sink.emit(json!({"type":"activity","activityId":"same-group","toolPresentation":{
            "kind":"chat_tool_activity","rows":[{"kind":"terminal","status":status,"command":"printf hello"}]
        }})).await.unwrap();
    }
    assert_eq!(requests.lock().await.len(), 1);
    server.abort();
}

#[tokio::test]
async fn grouped_turn_correlates_mcp_status_on_all_http_connectors() {
    for (platform, room, root, trigger) in [
        ("mattermost", "channel", "thread-root", "trigger"),
        ("discord", "12345", "12345", "7001"),
        (
            "slack",
            "CFIXTURE",
            "1600000000.000001",
            "1600000000.000005",
        ),
        ("telegram", "-1001234", "7002", "7001"),
    ] {
        let requests = Requests::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(any(transport))
            .with_state((platform, requests.clone()));
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        for (prompt, outcome, show_arguments) in [
            ("telegram-repeated-mcp-activity", "completed", false),
            ("telegram-repeated-mcp-activity", "completed", true),
            ("repeated-mcp-with-failure", "failed", false),
            ("repeated-mcp-with-failure", "failed", true),
        ] {
            requests.lock().await.clear();
            let dir = tempfile::tempdir().unwrap();
            let config = config::load(&json!({
                "rateLimitSeconds":0,"sessionStorePath":dir.path().join("store.json"),
                "toolMessages":{"showArguments":show_arguments,"showCommandPreview":true},
                "acp":{"defaultBackend":"codex","backends":{"codex":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[]}}}
            }).to_string(), &Default::default()).unwrap();
            let bridge = Bridge::new(config, Default::default(), dir.path().join("work")).unwrap();
            let mut event = Event::web("123", prompt);
            event.platform = platform.into();
            event.room = room.into();
            event.thread = root.into();
            event.id = trigger.into();
            event.direct = false;
            event.mentioned = true;
            let sink = PlatformSink::new(
                Platform::new(platform, &base, "fixture", "bot", "bridge"),
                event.clone(),
            );
            bridge.handle(event, &sink).await.unwrap();
            bridge.shutdown().await.unwrap();
            let sent = requests.lock().await;
            let (edits, posts): (Vec<_>, Vec<_>) =
                sent.iter().partition(|r| edit_endpoint(platform, r));
            let last = &edits.last().expect("edited group")["body"];
            if std::env::var_os("SHELL_ACTIVITY_FIXTURE_EVIDENCE").is_some() {
                println!(
                    "REPEAT-ALL {}",
                    json!({"platform":platform,"outcome":outcome,"showArguments":show_arguments,"activity":last})
                );
            }
            assert_eq!(posts.len(), 2, "{platform}: {sent:?}");
            let text = wire_text(platform, last).replace('\\', "");
            let heading = format!("⚙️ github.get_pr_info (2x) — {outcome}");
            assert_eq!(
                text.matches("github.get_pr_info").count(),
                1,
                "{platform}: {text}"
            );
            assert!(text.contains(&heading), "{platform}: {text}");
            assert!(edits.iter().any(|r| {
                wire_text(platform, &r["body"])
                    .replace('\\', "")
                    .contains("github.get_pr_info (2x) — running")
            }));
            assert_eq!(text.matches("printf hello").count(), 2, "{text}");
            assert!(
                text.contains("terminal") && text.contains("completed") && text.contains("failed")
            );
            assert!(
                !sent
                    .iter()
                    .any(|r| r.to_string().contains("private-mcp-argument"))
            );
            match platform {
                "telegram" => {
                    assert!(posts.iter().all(|r| r["body"]["message_thread_id"] == 7002));
                    assert!(edits.iter().all(|r| r["body"]["message_id"] == 9001));
                    let units = text.encode_utf16().collect::<Vec<_>>();
                    assert!(
                        last["entities"].as_array().unwrap().iter().any(|entity| {
                            if entity["type"] != "bold" {
                                return false;
                            }
                            let start = entity["offset"].as_u64().unwrap() as usize;
                            let end = start + entity["length"].as_u64().unwrap() as usize;
                            String::from_utf16(&units[start..end]).unwrap() == heading
                        }),
                        "{last}"
                    );
                }
                "slack" => {
                    assert!(edits.iter().all(|r| r["body"]["ts"] == "1600000000.000009"));
                    assert_eq!(
                        last["blocks"][0]["elements"][0]["elements"][0],
                        json!({"type":"text","text":heading,"style":{"bold":true}})
                    );
                }
                _ => {
                    use pulldown_cmark::{Event as MarkdownEvent, Parser, TagEnd};
                    let raw = wire_text(platform, last);
                    let mut bold = false;
                    let mut labels = Vec::new();
                    for event in Parser::new(&raw) {
                        match event {
                            MarkdownEvent::Start(pulldown_cmark::Tag::Strong) => {
                                bold = true;
                                labels.push(String::new());
                            }
                            MarkdownEvent::End(TagEnd::Strong) => bold = false,
                            MarkdownEvent::Text(text) if bold => {
                                labels.last_mut().unwrap().push_str(&text)
                            }
                            _ => {}
                        }
                    }
                    assert!(labels.contains(&heading), "{platform}: {raw}");
                }
            }
            assert_eq!(
                wire_text(platform, &posts.last().unwrap()["body"]),
                "Repeated activity fixture done."
            );
        }
        server.abort();
    }
}

#[tokio::test]
async fn standard_calls_edit_their_group_on_each_http_connector() {
    for (platform, room, root, id) in [
        ("mattermost", "channel", "thread-root", "trigger"),
        ("discord", "12345", "12345", "7001"),
        (
            "slack",
            "CFIXTURE",
            "1600000000.000001",
            "1600000000.000005",
        ),
        ("telegram", "-1001234", "7002", "7001"),
    ] {
        let requests = Requests::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(any(transport))
            .with_state((platform, requests.clone()));
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let dir = tempfile::tempdir().unwrap();
        let config = config::load(&json!({
            "rateLimitSeconds":0,"sessionStorePath":dir.path().join("store.json"),
            "toolMessages":{"showArguments":false},
            "acp":{"defaultBackend":"codex","backends":{"codex":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[]}}}
        }).to_string(), &Default::default()).unwrap();
        let bridge = Bridge::new(config, Default::default(), dir.path().join("work")).unwrap();
        let mut event = Event::web("123", "standard-tool-parity");
        event.platform = platform.into();
        event.room = room.into();
        event.thread = root.into();
        event.id = id.into();
        event.direct = false;
        event.mentioned = true;
        let sink = PlatformSink::new(
            Platform::new(platform, &base, "fixture", "bot", "bridge"),
            event.clone(),
        );
        bridge.handle(event, &sink).await.unwrap();
        bridge.shutdown().await.unwrap();
        server.abort();
        let sent = requests.lock().await;
        let (edits, posts): (Vec<_>, Vec<_>) =
            sent.iter().partition(|r| edit_endpoint(platform, r));
        assert_eq!(posts.len(), 2, "{platform}: {sent:?}");
        assert_eq!(
            wire_text(platform, &posts[1]["body"]),
            "Standard activity fixture done."
        );
        let settled = wire_text(
            platform,
            &edits.last().expect("edited activity group")["body"],
        )
        .replace('\\', "");
        for status in [
            "Reading file.txt — completed",
            "Writing — completed",
            "Editing — failed",
            "Searching files — outcome unavailable",
        ] {
            assert!(settled.contains(status), "{platform}: {settled}");
        }
        for marker in [
            "private-adapter-title",
            "private-pattern",
            "private-content",
            "/private/",
        ] {
            assert!(
                !sent.iter().any(|r| r.to_string().contains(marker)),
                "{platform}: {marker}"
            );
        }
    }
}

#[tokio::test]
async fn cancelled_telegram_turn_settles_the_existing_repeated_tool_notice() {
    for (prompt, expected) in [
        ("cancel-repeated-mcp-completed", "outcome unavailable"),
        (
            "cancel-repeated-mcp-failed",
            "failed; some outcomes unavailable",
        ),
    ] {
        let requests = Requests::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(any(transport))
            .with_state(("telegram", requests.clone()));
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let dir = tempfile::tempdir().unwrap();
        let cfg = config::load(&json!({
            "rateLimitSeconds":0,"sessionStorePath":dir.path().join("store.json"),
            "toolMessages":{"showCommandPreview":true},
            "acp":{"defaultBackend":"codex","backends":{"codex":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[]}}}
        }).to_string(), &Default::default()).unwrap();
        let bridge =
            Arc::new(Bridge::new(cfg, Default::default(), dir.path().join("work")).unwrap());
        let mut event = Event::web("123", prompt);
        event.platform = "telegram".into();
        event.room = "-1001234".into();
        event.thread = "7002".into();
        event.id = "7001".into();
        event.direct = false;
        event.mentioned = true;
        let platform = Platform::new("telegram", &base, "fixture", "bot", "bridge");
        let turn = {
            let bridge = bridge.clone();
            let event = event.clone();
            let sink = PlatformSink::new(platform.clone(), event.clone());
            tokio::spawn(async move { bridge.handle(event, &sink).await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if requests.lock().await.iter().any(|r| {
                    let text = wire_text("telegram", &r["body"]);
                    text.contains("fixture.lookup (2x) — running")
                        && text.contains("printf fixture-barrier")
                }) {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("both repeated calls are visible before cancellation");
        event.text = "/cancel".into();
        event.id = "7003".into();
        let sink = PlatformSink::new(platform, event.clone());
        bridge.handle(event, &sink).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), turn)
            .await
            .expect("cancelled turn completes")
            .unwrap()
            .unwrap();
        bridge.shutdown().await.unwrap();
        let sent = requests.lock().await;
        let (edits, posts): (Vec<_>, Vec<_>) =
            sent.iter().partition(|r| edit_endpoint("telegram", r));
        assert_eq!(
            posts
                .iter()
                .filter(|r| wire_text("telegram", &r["body"]).contains("fixture.lookup"))
                .count(),
            1,
            "{sent:?}"
        );
        assert!(
            sent.iter()
                .any(|r| wire_text("telegram", &r["body"]) == "Cancellation requested."),
            "{sent:?}"
        );
        assert!(
            edits.iter().all(|r| r["body"]["message_id"] == 9001),
            "{edits:?}"
        );
        let last = &edits.last().expect("activity receives final in-place edit")["body"];
        if std::env::var_os("SHELL_ACTIVITY_FIXTURE_EVIDENCE").is_some() {
            println!(
                "REPEAT-CANCELLED {}",
                json!({"expected":expected,"activity":last})
            );
        }
        let text = wire_text("telegram", last);
        assert!(
            text.lines()
                .any(|line| line == format!("⚙️ fixture.lookup (2x) — {expected}")),
            "{text}"
        );
        assert!(!text.contains("fixture.lookup (2x) — running"), "{text}");
        assert!(text.contains("printf fixture-barrier"), "{text}");
        server.abort();
    }
}
