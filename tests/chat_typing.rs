use axum::{Json, Router, extract::State, http::Uri, routing::post};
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
}

async fn accept(State(peer): State<Peer>, path: Uri, Json(body): Json<Value>) -> Json<Value> {
    let path = path.path().to_owned();
    peer.requests.send((path.clone(), body)).unwrap();
    if (path.ends_with("/typing") || path.ends_with("/sendChatAction"))
        && !peer
            .seen_typing
            .swap(true, std::sync::atomic::Ordering::SeqCst)
    {
        peer.release_first.notified().await;
    }
    Json(json!({"id":"123","ok":true,"result":{"message_id":123}}))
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

async fn run(kind: &str, typing_path: &str, reply_path: &str, typing_body: Value, refresh: u64) {
    let root = tempfile::tempdir().unwrap();
    let started = root.path().join("started");
    let release = root.path().join("release");
    let script = json!([{"startedFile":started,"releaseFile":release,"text":"fixture reply","stopReason":"end_turn"}]);
    let script_path = root.path().join("script.json");
    std::fs::write(&script_path, script.to_string()).unwrap();
    let cfg = config::load(
        &json!({"rateLimitSeconds":0,"sessionStorePath":root.path().join("store.json"),
            "acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],"env":{"ACP_FIXTURE_MATRIX_SCRIPT":script_path,"ACP_FIXTURE_MATRIX_COUNTER":root.path().join("count")}}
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
    let task = tokio::spawn({
        let bridge = bridge.clone();
        async move {
            bridge
                .handle(event.clone(), &PlatformSink::new(platform, event))
                .await
        }
    });
    let first = tokio::time::timeout(Duration::from_secs(6), incoming.recv()).await;
    let began_while_blocked = wait_for_prompt(&started).await;
    release_first.notify_one();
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
        began_while_blocked,
        "{kind} typing HTTP response blocked the actual ACP prompt"
    );
    assert_eq!(
        second.expect("typing refresh").unwrap(),
        (typing_path.into(), typing_body)
    );
    let (path, body) = reply.expect("terminal reply").unwrap();
    assert_eq!(path, reply_path);
    if kind == "telegram" {
        assert_eq!(body["message_thread_id"], 456);
        assert_eq!(body["text"], "fixture reply");
    } else {
        assert_eq!(body["content"], "fixture reply");
    }
    handled.unwrap().unwrap().unwrap();
    assert!(
        after_reply.is_err(),
        "{kind} typing did not stop after the reply: {after_reply:?}"
    );
}

#[tokio::test]
async fn telegram_typing_refreshes_during_a_held_acp_turn() {
    run(
        "telegram",
        "/botfixture/sendChatAction",
        "/botfixture/sendMessage",
        json!({"chat_id":"1234","action":"typing","message_thread_id":456}),
        4,
    )
    .await;
}

#[tokio::test]
async fn discord_typing_refreshes_during_a_held_acp_turn() {
    run(
        "discord",
        "/api/v10/channels/1234/typing",
        "/api/v10/channels/1234/messages",
        json!({}),
        8,
    )
    .await;
}
