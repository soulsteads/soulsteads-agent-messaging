use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, Uri, header::RETRY_AFTER},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use soulsteads_messaging::{
    config,
    connectors::http::{Platform, PlatformSink},
    runtime::{Bridge, Event},
};
use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};
use tokio::sync::{Notify, mpsc};

#[derive(Clone)]
struct Peer {
    requests: mpsc::UnboundedSender<(String, Value)>,
    release_first: Arc<Notify>,
    seen_typing: Arc<std::sync::atomic::AtomicBool>,
    throttled: bool,
}

async fn accept(State(peer): State<Peer>, path: Uri, Json(body): Json<Value>) -> Response {
    let path = path.path().to_owned();
    peer.requests.send((path.clone(), body)).unwrap();
    if (path.ends_with("/typing") || path.ends_with("/sendChatAction"))
        && !peer
            .seen_typing
            .swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        peer.release_first.notified().await;
        if peer.throttled {
            return (StatusCode::TOO_MANY_REQUESTS, [(RETRY_AFTER, "30")]).into_response();
        }
    }
    Json(json!({"id":"123","ok":true,"result":{"message_id":123}})).into_response()
}

async fn wait_for_prompt(started: &Path) -> bool {
    tokio::time::timeout(Duration::from_secs(1), async {
        while !started.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .is_ok()
}

#[derive(Clone, Copy)]
enum Scenario {
    Ordinary,
    LiveOutput,
    Throttled,
    PromptError,
}

async fn run(kind: &str, scenario: Scenario) {
    let (typing_path, reply_path, typing_body, refresh) = if kind == "telegram" {
        (
            "/botfixture/sendChatAction",
            "/botfixture/sendMessage",
            json!({"chat_id":"1234","action":"typing","message_thread_id":456}),
            4,
        )
    } else {
        (
            "/api/v10/channels/1234/typing",
            "/api/v10/channels/1234/messages",
            json!({}),
            8,
        )
    };
    let live = matches!(scenario, Scenario::LiveOutput);
    let throttled = matches!(scenario, Scenario::Throttled);
    let prompt_error = matches!(scenario, Scenario::PromptError);
    let root = tempfile::tempdir().unwrap();
    let started = root.path().join("started");
    let release = root.path().join("release");
    let release_updates = root.path().join("release-updates");
    let mut script = json!([{"startedFile":started,"releaseFile":release,"text":"fixture reply","stopReason":"end_turn"}]);
    if prompt_error {
        script[0]["error"] = true.into();
    }
    if live {
        script[0]["beforeUpdatesFile"] = json!(release_updates);
        script[0]["updates"] = json!([
            {"update":{"sessionUpdate":"tool_call","toolCallId":"command-1","title":"bash","kind":"execute","status":"in_progress"}},
            {"update":{"sessionUpdate":"tool_call_update","toolCallId":"command-1","title":"bash","status":"in_progress","rawOutput":{"output":"fixture live output"}}}
        ]);
    }
    let script_path = root.path().join("script.json");
    std::fs::write(&script_path, script.to_string()).unwrap();
    let cfg = config::load(
        &json!({"rateLimitSeconds":0,"sessionStorePath":root.path().join("store.json"),
            "acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],"env":{"ACP_FIXTURE_MATRIX_SCRIPT":script_path,"ACP_FIXTURE_MATRIX_COUNTER":root.path().join("count")}},
            "toolMessages":{"mode":"hermes","showCalls":false,"showOutputFor":["bash"]}
        }).to_string(),
        &BTreeMap::new(),
    ).unwrap();
    let bridge = Arc::new(Bridge::new(cfg, BTreeMap::new(), root.path().join("sessions")).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (requests, mut incoming) = mpsc::unbounded_channel();
    let release_first = Arc::new(Notify::new());
    let peer = Peer {
        requests,
        release_first: release_first.clone(),
        seen_typing: Arc::default(),
        throttled,
    };
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().fallback(post(accept)).with_state(peer),
        )
        .await
        .unwrap();
    });
    let platform = Platform::new(kind, &format!("http://{address}"), "fixture", "42", "agent");
    let event = Event {
        platform: kind.into(),
        room: "1234".into(),
        thread: "456".into(),
        id: "789".into(),
        reply_to: None,
        user: "1011".into(),
        text: "hello".into(),
        direct: false,
        mentioned: true,
        bot: false,
        images: vec![],
    };
    // Keep the sink alive after handle returns so Drop cannot mask a missed stop.
    let sink = Arc::new(PlatformSink::new(platform, event.clone()));
    let task = tokio::spawn({
        let bridge = bridge.clone();
        let sink = sink.clone();
        async move { bridge.handle(event, sink.as_ref()).await }
    });
    let first = tokio::time::timeout(Duration::from_secs(6), incoming.recv()).await;
    let began_while_blocked = if live {
        false
    } else {
        wait_for_prompt(&started).await
    };
    release_first.notify_one();
    std::fs::write(&release_updates, "release").unwrap();
    let live_output = if live {
        Some(tokio::time::timeout(Duration::from_secs(3), incoming.recv()).await)
    } else {
        None
    };
    let second = tokio::time::timeout(Duration::from_secs(refresh + 2), incoming.recv()).await;
    std::fs::write(&release, "release").unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(6), incoming.recv()).await;
    let handled = tokio::time::timeout(Duration::from_secs(6), task).await;
    bridge.shutdown().await.unwrap();
    let after_reply = tokio::time::timeout(Duration::from_secs(refresh + 1), incoming.recv()).await;
    server.abort();
    assert_eq!(
        first.unwrap().unwrap(),
        (typing_path.into(), typing_body.clone())
    );
    assert!(
        live || began_while_blocked,
        "{kind} typing HTTP response blocked the actual ACP prompt"
    );
    if let Some(output) = live_output {
        let (path, body) = output
            .expect("live tool output before releasing ACP")
            .unwrap();
        assert_eq!(path, reply_path);
        let text = body[if kind == "telegram" {
            "text"
        } else {
            "content"
        }]
        .as_str()
        .unwrap();
        assert!(
            text.contains("fixture live output"),
            "{kind} did not deliver tool output: {text}"
        );
    }
    if throttled {
        assert!(
            second.is_err(),
            "{kind} refreshed typing during Retry-After: {second:?}"
        );
    } else {
        assert_eq!(
            second.expect("typing refresh while ACP is held").unwrap(),
            (typing_path.into(), typing_body)
        );
    }
    let (path, body) = reply.expect("terminal reply").unwrap();
    assert_eq!(path, reply_path);
    let expected = if prompt_error {
        "Request failed. Backend: opencode. Stage: Processing the request. The backend reported authentication required (ACP -32000). Check the backend's own sign-in or provider configuration. Use /bridge-config (or /bridge_config) for Messaging setup guidance."
    } else {
        "fixture reply"
    };
    if kind == "telegram" {
        assert_eq!(body["message_thread_id"], 456);
        assert_eq!(body["text"], expected);
    } else {
        assert_eq!(body["content"], expected);
    }
    let result = handled.unwrap().unwrap();
    assert_eq!(
        result.is_err(),
        prompt_error,
        "unexpected result: {result:?}"
    );
    assert!(
        after_reply.is_err(),
        "{kind} typing did not stop after the reply: {after_reply:?}"
    );
}

#[tokio::test]
async fn telegram_typing_refreshes_during_a_held_acp_turn() {
    run("telegram", Scenario::Ordinary).await;
}

#[tokio::test]
async fn discord_typing_refreshes_during_a_held_acp_turn() {
    run("discord", Scenario::Ordinary).await;
}

#[tokio::test]
async fn telegram_typing_survives_live_tool_output() {
    run("telegram", Scenario::LiveOutput).await;
}

#[tokio::test]
async fn discord_typing_survives_live_tool_output() {
    run("discord", Scenario::LiveOutput).await;
}

#[tokio::test]
async fn telegram_typing_respects_rate_limit() {
    run("telegram", Scenario::Throttled).await;
}

#[tokio::test]
async fn discord_typing_respects_rate_limit() {
    run("discord", Scenario::Throttled).await;
}

#[tokio::test]
async fn telegram_typing_stops_after_prompt_error() {
    run("telegram", Scenario::PromptError).await;
}

#[tokio::test]
async fn discord_typing_stops_after_prompt_error() {
    run("discord", Scenario::PromptError).await;
}
