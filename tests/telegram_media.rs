use axum::{
    Json, Router,
    extract::{Request, State},
    response::{IntoResponse, Response},
    routing::any,
};
use serde_json::{Value, json};
use soulsteads_messaging::{
    config,
    connectors::http::{Platform, PlatformSink},
    runtime::Bridge,
};
use std::{collections::BTreeMap, future::IntoFuture, sync::Arc};
use tokio::sync::Mutex;
#[derive(Clone, Default)]
struct Fixture(Arc<Mutex<Vec<String>>>);
async fn handler(State(state): State<Fixture>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    state.0.lock().await.push(path.clone());
    if path.contains("/file/") {
        return ([("content-type", "text/plain")], "document fixture").into_response();
    }
    Json(json!({"ok":true,"result":{"file_id":"fixture-file","file_size":16,"file_path":"documents/file.txt"}})).into_response()
}
#[tokio::test]
async fn telegram_downloads_after_admission_into_isolated_workspace_with_safe_filename() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = Fixture::default();
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .fallback(any(handler))
                .with_state(state.clone()),
        )
        .into_future(),
    );
    let directory = tempfile::tempdir().unwrap();
    let configuration=config::load(&json!({"rateLimitSeconds":0,"sessionStorePath":directory.path().join("store.json"),"telegram":{"allowedUsers":["7"]}}).to_string(),&BTreeMap::new()).unwrap();
    let bridge = Bridge::new(
        configuration,
        BTreeMap::new(),
        directory.path().join("sessions"),
    )
    .unwrap();
    let platform = Platform::new("telegram", &base, "fixture-token", "BOT", "bridge");
    let mut message = json!({"message":{"message_id":1,"chat":{"id":123,"type":"private"},"from":{"id":8},"document":{"file_id":"fixture-file","file_name":"../../untrusted.txt","file_size":16,"mime_type":"text/plain"}}});
    assert!(platform.prepare(&bridge, &message).await.unwrap().is_none());
    assert!(state.0.lock().await.is_empty());
    message["message"]["from"]["id"] = 7.into();
    let event = platform.prepare(&bridge, &message).await.unwrap().unwrap();
    assert!(event.text.contains("[Attached file:"));
    assert!(event.text.contains("User sent a file attachment"));
    let root = bridge.working_directory(&event);
    let files = std::fs::read_dir(root.join("uploads"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 1);
    assert_eq!(std::fs::read(&files[0]).unwrap(), b"document fixture");
    assert!(
        files[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".txt")
    );
    assert!(
        state
            .0
            .lock()
            .await
            .iter()
            .any(|path| path == "/file/botfixture-token/documents/file.txt")
    );
    server.abort();
}

#[tokio::test]
async fn telegram_rejects_encoded_traversal_before_file_download() {
    let file_requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed = file_requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(any(move |request: Request| {
        let observed = observed.clone();
        async move {
            if request.uri().path().ends_with("getFile") {
                Json(json!({"ok":true,"result":{"file_path":"documents/%2e%2e/secret.txt"}}))
                    .into_response()
            } else {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                "must not download".into_response()
            }
        }
    }));
    let server = tokio::spawn(axum::serve(listener, router).into_future());
    let directory = tempfile::tempdir().unwrap();
    let configuration = config::load(
        &json!({"rateLimitSeconds":0,"sessionStorePath":directory.path().join("store.json")})
            .to_string(),
        &BTreeMap::new(),
    )
    .unwrap();
    let bridge = Bridge::new(
        configuration,
        BTreeMap::new(),
        directory.path().join("sessions"),
    )
    .unwrap();
    let platform = Platform::new("telegram", &base, "fixture-token", "bot", "bridge");
    let message = json!({"message":{"message_id":1,"chat":{"id":123,"type":"private"},"from":{"id":7},"document":{"file_id":"fixture","file_name":"file.txt"}}});
    let event = platform.prepare(&bridge, &message).await.unwrap().unwrap();
    assert!(!event.text.contains("[Attached file:"));
    assert_eq!(file_requests.load(std::sync::atomic::Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn telegram_animation_compatibility_alias_downloads_once() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = Fixture::default();
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .fallback(any(handler))
                .with_state(state.clone()),
        )
        .into_future(),
    );
    let directory = tempfile::tempdir().unwrap();
    let configuration = config::load(
        &json!({"rateLimitSeconds":0,"sessionStorePath":directory.path().join("store.json"),"telegram":{"allowedUsers":["7"]}}).to_string(),
        &BTreeMap::new(),
    ).unwrap();
    let bridge = Bridge::new(
        configuration,
        BTreeMap::new(),
        directory.path().join("sessions"),
    )
    .unwrap();
    let platform = Platform::new("telegram", &base, "fixture-token", "BOT", "bridge");
    let message = json!({"message":{"message_id":2,"chat":{"id":123,"type":"private"},"from":{"id":7},"caption":"Review this GIF","animation":{"file_id":"same-file","file_unique_id":"same-unique","file_name":"clip.gif","mime_type":"video/mp4","file_size":16,"duration":2,"width":10,"height":10},"document":{"file_id":"same-file","file_unique_id":"same-unique","file_name":"clip.gif","mime_type":"video/mp4","file_size":16}}});
    let event = platform.prepare(&bridge, &message).await.unwrap().unwrap();
    assert_eq!(
        state
            .0
            .lock()
            .await
            .iter()
            .filter(|path| path.ends_with("getFile"))
            .count(),
        1
    );
    assert_eq!(
        std::fs::read_dir(bridge.working_directory(&event).join("uploads"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(event.text.matches("[Attached file:").count(), 1);
    server.abort();
}

#[tokio::test]
async fn telegram_failed_attachment_download_warns_sender_and_skips_caption_turn() {
    check_unavailable_attachment(Some("documents/file.txt"), false).await;
}

#[tokio::test]
async fn telegram_missing_file_path_warns_sender_and_skips_caption_turn() {
    check_unavailable_attachment(None, false).await;
}

#[tokio::test]
async fn telegram_cancel_caption_dispatches_without_attachment_requests() {
    check_unavailable_attachment(Some("documents/file.txt"), true).await;
}

async fn check_unavailable_attachment(file_path: Option<&'static str>, cancel: bool) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = Fixture::default();
    let replies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let router = Router::new().fallback(any({
        let state = state.clone();
        let replies = replies.clone();
        move |request: Request| {
            let state = state.clone();
            let replies = replies.clone();
            async move {
                let path = request.uri().path().to_owned();
                state.0.lock().await.push(path.clone());
                if path.ends_with("sendMessage") {
                    let bytes = axum::body::to_bytes(request.into_body(), 4096).await.unwrap();
                    replies.lock().await.push(serde_json::from_slice(&bytes).unwrap());
                    return Json(json!({"ok":true,"result":{"message_id":99}})).into_response();
                }
                if path.ends_with("getFile") {
                    let mut file = json!({"file_id":"fixture-file","file_unique_id":"fixture-unique","file_size":16});
                    if let Some(path) = file_path {
                        file["file_path"] = json!(path);
                    }
                    return Json(json!({"ok":true,"result":file})).into_response();
                }
                if path.contains("/file/") {
                    return (axum::http::StatusCode::BAD_GATEWAY, "offline").into_response();
                }
                Json(json!({"ok":true,"result":{"message_id":99}})).into_response()
            }
        }
    }));
    let server = tokio::spawn(axum::serve(listener, router).into_future());
    let directory = tempfile::tempdir().unwrap();
    let configuration = config::load(
        &json!({"rateLimitSeconds":0,"sessionStorePath":directory.path().join("store.json"),"telegram":{"allowedUsers":["7"]}}).to_string(),
        &BTreeMap::new(),
    ).unwrap();
    let bridge = Bridge::new(
        configuration,
        BTreeMap::new(),
        directory.path().join("sessions"),
    )
    .unwrap();
    let platform = Platform::new("telegram", &base, "fixture-token", "BOT", "bridge");
    let caption = if cancel {
        "/cancel"
    } else {
        "Summarize the attached CSV"
    };
    let mut message = json!({"message":{"message_id":3,"chat":{"id":123,"type":"private"},"from":{"id":7},"caption":caption,"document":{"file_id":"fixture-file","file_name":"inventory.csv","file_size":16}}});
    let mut expected_paths = Vec::new();
    if cancel {
        message["message"]["from"]["id"] = json!(8);
        assert!(platform.prepare(&bridge, &message).await.unwrap().is_none());
        assert!(state.0.lock().await.is_empty());
        message["message"]["from"]["id"] = json!(7);
        let event =
            platform.prepare(&bridge, &message).await.unwrap().expect(
                "admitted /cancel must reach dispatch even if its attachment is unavailable",
            );
        assert_eq!(event.text, "/cancel");
        let sink = PlatformSink::new(platform.clone(), event.clone());
        bridge.handle(event, &sink).await.unwrap();
    } else {
        assert!(
            platform.prepare(&bridge, &message).await.unwrap().is_none(),
            "unavailable attachment must not admit the caption alone"
        );
        expected_paths.push("/botfixture-token/getFile");
        if file_path.is_some() {
            expected_paths.push("/file/botfixture-token/documents/file.txt");
        }
        assert!(!directory.path().join("sessions").exists());
    }
    expected_paths.push("/botfixture-token/sendMessage");
    assert_eq!(*state.0.lock().await, expected_paths);
    let replies = replies.lock().await;
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["chat_id"], "123");
    let text = replies[0]["text"].as_str().unwrap();
    if cancel {
        assert_eq!(text, "Cancellation requested.");
    } else {
        assert!(text.contains("wasn't provided to the agent"));
    }
    server.abort();
}
