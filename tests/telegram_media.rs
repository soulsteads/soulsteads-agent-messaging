use axum::{
    Json, Router,
    extract::{Request, State},
    response::{IntoResponse, Response},
    routing::any,
};
use serde_json::json;
use soulsteads_messaging::{config, connectors::http::Platform, runtime::Bridge};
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
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state = Fixture::default();
    let notice = Arc::new(Mutex::new(String::new()));
    let router = Router::new().fallback(any({
        let state = state.clone();
        let notice = notice.clone();
        move |request: Request| {
            let state = state.clone();
            let notice = notice.clone();
            async move {
                let path = request.uri().path().to_owned();
                state.0.lock().await.push(path.clone());
                if path.ends_with("sendMessage") {
                    let bytes = axum::body::to_bytes(request.into_body(), 4096).await.unwrap();
                    *notice.lock().await = serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["text"].as_str().unwrap().to_owned();
                    return Json(json!({"ok":true,"result":{"message_id":99}})).into_response();
                }
                if path.ends_with("getFile") {
                    return Json(json!({"ok":true,"result":{"file_size":16,"file_path":"documents/file.txt"}})).into_response();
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
    let message = json!({"message":{"message_id":3,"chat":{"id":123,"type":"private"},"from":{"id":7},"caption":"Summarize the attached CSV","document":{"file_id":"fixture-file","file_name":"inventory.csv","file_size":16}}});
    assert!(platform.prepare(&bridge, &message).await.unwrap().is_none());
    let paths = state.0.lock().await;
    assert!(paths.iter().any(|path| path.ends_with("sendMessage")));
    assert!(notice.lock().await.contains("wasn't provided to the agent"));
    assert_eq!(
        paths.iter().filter(|path| path.contains("/file/")).count(),
        1
    );
    assert!(!directory.path().join("sessions").exists());
    server.abort();
}
