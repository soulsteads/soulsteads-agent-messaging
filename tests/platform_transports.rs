use async_trait::async_trait;
use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, header::RETRY_AFTER},
    response::IntoResponse,
    routing::any,
};
use serde_json::{Value, json};
use soulsteads_messaging::{
    config,
    connectors::http::Platform,
    runtime::{Bridge, Sink},
};
use std::{
    collections::BTreeMap,
    future::IntoFuture,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

#[derive(Clone, Default)]
struct Server(Arc<Mutex<Vec<(String, String, String)>>>);
async fn endpoint(State(state): State<Server>, request: Request) -> impl IntoResponse {
    let path = request.uri().path().to_owned();
    let host = request
        .headers()
        .get("host")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let token = request
        .headers()
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let bytes = axum::body::to_bytes(request.into_body(), 25 * 1024 * 1024)
        .await
        .unwrap();
    let body = String::from_utf8_lossy(&bytes).to_string();
    let mut requests = state.0.lock().await;
    let first = !requests
        .iter()
        .any(|(previous, _, _)| previous.contains("sendMessage"));
    requests.push((path.clone(), token, body));
    if first && path.contains("sendMessage") {
        return (
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            axum::Json(json!({"ok":false,"error_code":429,"parameters":{"retry_after":0}})),
        )
            .into_response();
    }
    axum::Json(if path.contains("files.getUploadURLExternal") {
        json!({"ok":true,"file_id":"file-1","upload_url":format!("http://{host}/uploads")})
    } else if path == "/api/files.completeUploadExternal" {
        json!({"ok":true,"files":[{"id":"file-1"}]})
    } else if path.contains("files") {
        json!({"file_infos":[{"id":"file-1"}]})
    } else if path.contains("send") {
        json!({"ok":true,"result":{"message_id":17}})
    } else if path.contains("chat.") {
        json!({"ok":true,"ts":"1740000002.000001"})
    } else {
        json!({"id":"17"})
    })
    .into_response()
}

struct PlatformSink {
    platform: Platform,
    event: soulsteads_messaging::runtime::Event,
}
#[async_trait]
impl Sink for PlatformSink {
    async fn emit(&self, value: Value) -> anyhow::Result<()> {
        if value["type"] == "response" {
            self.platform
                .send(&self.event, value["text"].as_str().unwrap())
                .await?;
        }
        Ok(())
    }
}
async fn send_telegram_with_plain_text_rejection(
    status: StatusCode,
    retry_after: Option<&'static str>,
    rejection_count: usize,
) -> (anyhow::Result<String>, Vec<(Instant, Value)>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().route(
        "/botfake-token/sendMessage",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let seen = seen.clone();
            async move {
                let mut seen = seen.lock().await;
                seen.push((Instant::now(), body));
                if seen.len() <= rejection_count {
                    let mut response = (status, "Plain-text proxy response").into_response();
                    if let Some(delay) = retry_after {
                        response
                            .headers_mut()
                            .insert(RETRY_AFTER, delay.parse().unwrap());
                    }
                    response
                } else {
                    axum::Json(json!({"ok":true,"result":{"message_id":17}})).into_response()
                }
            }
        }),
    );
    let task = tokio::spawn(axum::serve(listener, router).into_future());
    let platform = Platform::new("telegram", &base, "fake-token", "bot", "bridge");
    let event = platform
        .map(&json!({"message":{
            "message_id":1,"chat":{"id":-123,"type":"supergroup"},"from":{"id":7},
            "is_topic_message":true,"message_thread_id":9,"text":"!oc hello"
        }}))
        .unwrap();
    let result = platform.send(&event, "Answer after the rate limit").await;
    task.abort();
    let requests = std::mem::take(&mut *requests.lock().await);
    (result, requests)
}

#[tokio::test]
async fn telegram_retries_same_topic_reply_after_plain_text_rate_limit() {
    let (result, requests) =
        send_telegram_with_plain_text_rejection(StatusCode::TOO_MANY_REQUESTS, Some("1"), 1).await;
    assert_eq!(result.unwrap(), "17");
    assert_eq!(requests.len(), 2);
    assert!(requests[1].0 - requests[0].0 >= Duration::from_secs(1));
    assert_eq!(requests[0].1, requests[1].1);
    assert_eq!(requests[1].1["message_thread_id"], 9);
    assert_eq!(requests[1].1["text"], "Answer after the rate limit");
}

#[tokio::test]
async fn telegram_does_not_retry_plain_text_without_explicit_rate_limit_and_valid_delay() {
    for (status, delay) in [
        (StatusCode::OK, Some("0")),
        (StatusCode::SERVICE_UNAVAILABLE, Some("0")),
        (StatusCode::TOO_MANY_REQUESTS, None),
        (StatusCode::TOO_MANY_REQUESTS, Some("invalid")),
        (StatusCode::TOO_MANY_REQUESTS, Some("-1")),
        (StatusCode::TOO_MANY_REQUESTS, Some("NaN")),
    ] {
        let (result, requests) = send_telegram_with_plain_text_rejection(status, delay, 1).await;
        assert!(result.is_err(), "case: {status} {delay:?}");
        assert_eq!(requests.len(), 1, "case: {status} {delay:?}");
    }
}

#[tokio::test]
async fn telegram_plain_text_rate_limit_uses_existing_retry_budget() {
    let (result, requests) =
        send_telegram_with_plain_text_rejection(StatusCode::TOO_MANY_REQUESTS, Some("0"), 6).await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("retries exhausted (429)")
    );
    assert_eq!(requests.len(), 6);
}

#[tokio::test]
async fn four_adapters_map_real_wire_events_and_auth_send_edit_upload() {
    let server = Server::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .fallback(any(endpoint))
                .with_state(server.clone()),
        )
        .into_future(),
    );
    let directory = tempfile::tempdir().unwrap();
    let config = config::load(&json!({"rateLimitSeconds":0,"sessionStorePath":directory.path().join("store.json"),"acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[]}}).to_string(),&BTreeMap::new()).unwrap();
    let bridge = Bridge::new(config, BTreeMap::new(), directory.path().join("sessions")).unwrap();
    let cases = [
        (
            "telegram",
            json!({"message":{"message_id":1,"chat":{"id":-123,"type":"supergroup"},"from":{"id":7},"is_topic_message":true,"message_thread_id":9,"text":"!oc hello"}}),
        ),
        (
            "mattermost",
            json!({"event":"posted","data":{"post":json!({"id":"one","channel_id":"room","user_id":"7","root_id":"root","message":"!oc hello"}).to_string(),"channel_type":"O"}}),
        ),
        (
            "discord",
            json!({"t":"MESSAGE_CREATE","d":{"id":"one","channel_id":"room","guild_id":"guild","author":{"id":"7","bot":false},"content":"!oc hello"}}),
        ),
        (
            "slack",
            json!({
                "type":"events_api",
                "envelope_id":"fixture-envelope",
                "payload":{
                    "type":"event_callback",
                    "team_id":"T123",
                    "event_id":"Ev123",
                    "event":{
                        "type":"message",
                        "channel_type":"channel",
                        "user":"U123",
                        "channel":"C123",
                        "ts":"1740000001.000001",
                        "thread_ts":"1740000000.000001",
                        "text":"!oc hello"
                    }
                }
            }),
        ),
    ];
    for (kind, message) in cases {
        let platform = Platform::new(kind, &base, "fake-token", "bot", "bridge");
        let event = platform
            .map(&message)
            .unwrap_or_else(|| panic!("{kind} wire event should map"));
        if kind != "discord" {
            assert!(!event.thread.is_empty());
        }
        bridge
            .handle(
                event.clone(),
                &PlatformSink {
                    platform: platform.clone(),
                    event: event.clone(),
                },
            )
            .await
            .unwrap();
        let post_id = if kind == "slack" {
            "1740000002.000001"
        } else {
            "17"
        };
        platform.edit(&event, post_id, "updated").await.unwrap();
        platform
            .upload(&event, "document.txt", b"safe document".to_vec())
            .await
            .unwrap();
    }
    bridge.shutdown().await.unwrap();
    let requests = server.0.lock().await;
    assert!(
        requests
            .iter()
            .any(|(path, _, body)| path.contains("sendMessage")
                && body.contains("hello world")
                && body.contains("message_thread_id"))
    );
    assert!(
        requests
            .iter()
            .any(|(path, token, body)| path == "/api/v4/posts"
                && token == "Bearer fake-token"
                && body.contains("root_id"))
    );
    assert!(requests.iter().any(
        |(path, token, _)| path.contains("channels/room/messages") && token == "Bot fake-token"
    ));
    let slack_request = |endpoint| {
        let (_, token, body) = requests
            .iter()
            .find(|(path, _, _)| path == endpoint)
            .unwrap();
        assert_eq!(token, "Bearer fake-token");
        serde_json::from_str::<Value>(body).unwrap()
    };
    let slack_post = slack_request("/api/chat.postMessage");
    assert_eq!(slack_post["channel"], "C123");
    assert_eq!(slack_post["thread_ts"], "1740000000.000001");
    assert_eq!(slack_post["text"], "hello world");
    let slack_edit = slack_request("/api/chat.update");
    assert_eq!(slack_edit["ts"], "1740000002.000001");
    assert_eq!(slack_edit["text"], "updated");
    let slack_upload = slack_request("/api/files.completeUploadExternal");
    assert_eq!(slack_upload["channel_id"], "C123");
    assert_eq!(slack_upload["thread_ts"], "1740000000.000001");
    assert_eq!(slack_upload["files"][0]["id"], "file-1");
    assert!(
        requests
            .iter()
            .any(|(_, _, body)| body.contains("safe document"))
    );
    assert_eq!(
        requests
            .iter()
            .filter(|(path, _, _)| path.contains("sendMessage"))
            .count(),
        2
    );
    task.abort();
}

#[tokio::test]
async fn native_adapter_edits_one_cumulative_tool_trace_preserving_initial_names() {
    let fixture = Server::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .fallback(any(endpoint))
                .with_state(fixture.clone()),
        )
        .into_future(),
    );
    let directory = tempfile::tempdir().unwrap();
    let configuration=config::load(&json!({"rateLimitSeconds":0,"sessionStorePath":directory.path().join("store.json"),"acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[]},"toolMessages":{"mode":"trace","showArguments":true}}).to_string(),&BTreeMap::new()).unwrap();
    let bridge = Bridge::new(
        configuration,
        BTreeMap::new(),
        directory.path().join("sessions"),
    )
    .unwrap();
    let platform = Platform::new("mattermost", &base, "fixture-token", "BOT", "bridge");
    let event=platform.map(&json!({"event":"posted","data":{"post":json!({"id":"one","channel_id":"room","user_id":"7","message":"!oc tools"}).to_string(),"channel_type":"O"}})).unwrap();
    let sink = soulsteads_messaging::connectors::http::PlatformSink::new(platform, event.clone());
    bridge.handle(event, &sink).await.unwrap();
    bridge.shutdown().await.unwrap();
    let requests = fixture.0.lock().await;
    let messages: Vec<Value> = requests
        .iter()
        .filter(|(path, _, _)| path.starts_with("/api/v4/posts"))
        .map(|(_, _, body)| serde_json::from_str(body).unwrap())
        .collect();
    assert!(
        messages
            .iter()
            .any(|body| body["message"].as_str().is_some_and(|text| text
                .contains("Tool trace (completed)")
                && text
                    .lines()
                    .any(|line| line == "[completed] 📖 Reading notes.txt")
                && text
                    .lines()
                    .any(|line| line == "[completed] 🔎 Searching files for test")))
    );
    assert_eq!(
        messages
            .iter()
            .filter(|body| body["message"]
                .as_str()
                .is_some_and(|text| text.contains("Tool trace")))
            .count(),
        4
    );
    assert!(
        requests
            .iter()
            .any(|(path, _, _)| path == "/api/v4/posts/17/patch")
    );
    server.abort();
}

#[tokio::test]
async fn mattermost_system_posts_are_rejected_and_allowed_channels_gate_admission() {
    let server = Server::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .fallback(any(endpoint))
                .with_state(server.clone()),
        )
        .into_future(),
    );
    let directory = tempfile::tempdir().unwrap();
    let configuration = config::load(&json!({"rateLimitSeconds":0,"mattermost":{"allowedChannels":["permitted"]},"sessionStorePath":directory.path().join("store.json"),"acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[]}}).to_string(), &BTreeMap::new()).unwrap();
    let bridge = Bridge::new(
        configuration,
        BTreeMap::new(),
        directory.path().join("sessions"),
    )
    .unwrap();
    let platform = Platform::new("mattermost", &base, "token", "BOT", "bridge");
    let system = json!({"event":"posted","data":{"post":json!({"id":"sys","channel_id":"permitted","user_id":"human","type":"system_join_channel","message":"!oc hello"}).to_string(),"channel_type":"O"}});
    assert!(
        platform.map(&system).is_none(),
        "system post must not enter bridge"
    );
    let denied = json!({"event":"posted","data":{"post":json!({"id":"denied","channel_id":"other","user_id":"human","message":"!oc hello"}).to_string(),"channel_type":"O"}});
    assert!(
        platform.prepare(&bridge, &denied).await.unwrap().is_none(),
        "unlisted channel must fail closed"
    );
    bridge.shutdown().await.unwrap();
    assert!(
        server.0.lock().await.is_empty(),
        "rejected events must not trigger REST or ACP work"
    );
    task.abort();
}

#[tokio::test]
async fn mattermost_upload_keeps_image_metadata_bytes_caption_and_thread() {
    use axum::{Json, extract::Multipart, routing::post};
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let png = STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4n6DwHwAGYAJ/t9do/QAAAABJRU5ErkJggg==")
        .unwrap();
    let expected = png.clone();
    let app = Router::new()
        .route("/api/v4/files", post(move |mut fields: Multipart| {
            let expected = expected.clone();
            async move {
                let room = fields.next_field().await.unwrap().unwrap();
                assert_eq!(room.name(), Some("channel_id"));
                assert_eq!(room.text().await.unwrap(), "room");
                let image = fields.next_field().await.unwrap().unwrap();
                assert_eq!(image.name(), Some("files"));
                assert_eq!(image.file_name(), Some("Image.png"));
                assert_eq!(image.content_type(), Some("image/png"));
                assert_eq!(image.bytes().await.unwrap().as_ref(), &expected[..]);
                assert!(fields.next_field().await.unwrap().is_none());
                Json(json!({"file_infos":[{"id":"file-1"}]}))
            }
        }))
        .route("/api/v4/posts", post(|Json(post): Json<Value>| async move {
            assert_eq!(post, json!({
                "channel_id":"room","root_id":"original-root","message":"Image","file_ids":["file-1"]
            }));
            Json(json!({"id":"posted-image"}))
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(axum::serve(listener, app).into_future());
    let platform = Platform::new("mattermost", &base, "fixture-token", "bot", "bridge");
    let event = platform.map(&json!({
        "event":"posted",
        "data":{
           "post":json!({"id":"input","channel_id":"room","user_id":"7","root_id":"original-root","message":"fixture:media"}).to_string(),
           "channel_type":"O"
        }
    })).unwrap();
    let sink = soulsteads_messaging::connectors::http::PlatformSink::new(platform, event);
    sink.upload("Image", "image/png", png).await.unwrap();
    server.abort();
}
