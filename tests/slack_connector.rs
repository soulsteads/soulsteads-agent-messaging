use axum::{Json, Router, body::Bytes, extract::Request, routing::any};
use serde_json::{Value, json};
use soulsteads_messaging::{
    config,
    connectors::http::{Platform, PlatformSink},
    runtime::{Bridge, Event, Sink},
};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::sync::{mpsc, watch};

fn fixture() -> (tempfile::TempDir, Value) {
    let directory = tempfile::tempdir().unwrap();
    let mut config = config::defaults();
    config["sessionStorePath"] = json!(directory.path().join("store.json"));
    config["slack"]["allowedUsers"] = json!(["UOWNER"]);
    (directory, config)
}

fn envelope(event: Value) -> Value {
    json!({"type":"events_api","envelope_id":"fixture","payload":{
        "type":"event_callback","team_id":"TTEAM","event_id":"Ev1","event":event
    }})
}

#[tokio::test]
async fn routes_dms_mentions_and_only_admitted_channel_traffic() {
    let (dir, mut config) = fixture();
    config["slack"]["allowedChannels"] = json!(["CALLOWED"]);
    let bridge = Bridge::new(config, BTreeMap::new(), dir.path().join("sessions")).unwrap();
    let platform = Platform::new("slack", "https://slack.com", "unused", "UBOT", "");
    let mut message = json!({"type":"message","channel_type":"im","channel":"DDM",
        "user":"UOWNER","text":"hello &amp; &lt;world&gt;","ts":"1234567890.000001"});
    let event = platform
        .prepare(&bridge, &envelope(message.clone()))
        .await
        .unwrap()
        .unwrap();
    assert!(event.direct && !event.mentioned);
    assert_eq!(event.text, "hello & <world>");
    assert_eq!(bridge.context(&event), "DDM");

    message["type"] = json!("app_mention");
    message["channel_type"] = json!("channel");
    message["channel"] = json!("CALLOWED");
    message["text"] = json!("hey <@UBOT> ask <@UOTHER> &amp; check");
    let event = platform
        .prepare(&bridge, &envelope(message.clone()))
        .await
        .unwrap()
        .unwrap();
    assert!(event.mentioned && !event.direct);
    assert_eq!(event.text, "hey ask <@UOTHER> & check");
    assert_eq!(bridge.context(&event), "CALLOWED:1234567890.000001");

    for (field, value) in [
        ("channel", json!("CBLOCKED")),
        ("user", json!("UOTHER")),
        ("user", json!("UBOT")),
        ("bot_id", json!("BOTHER")),
        ("subtype", json!("message_changed")),
        ("ts", json!("")),
        ("type", json!("message_deleted")),
    ] {
        let mut rejected = message.clone();
        rejected[field] = value;
        assert!(
            platform
                .prepare(&bridge, &envelope(rejected))
                .await
                .unwrap()
                .is_none(),
            "{field}"
        );
    }
    let mut unsupported = envelope(message.clone());
    unsupported["type"] = json!("interactive");
    assert!(
        platform
            .prepare(&bridge, &unsupported)
            .await
            .unwrap()
            .is_none()
    );

    message["type"] = json!("message");
    message["text"] = json!("/config");
    for (channel, kind, admitted) in [
        ("DDM", "im", true),
        ("CALLOWED", "channel", true),
        ("CBLOCKED", "channel", false),
    ] {
        message["channel"] = json!(channel);
        message["channel_type"] = json!(kind);
        let event = platform
            .prepare(&bridge, &envelope(message.clone()))
            .await
            .unwrap();
        assert_eq!(event.is_some(), admitted, "{channel}");
        if let Some(event) = event {
            assert!(bridge.reserved_config(&event));
        }
    }
}

#[derive(Debug)]
struct Call {
    path: String,
    auth: Option<String>,
    content_type: String,
    body: Bytes,
}

async fn http_fixture(
    ws_url: Option<String>,
) -> (String, mpsc::Receiver<Call>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upload_url = format!("{base}/upload");
    let (tx, rx) = mpsc::channel(32);
    let app = Router::new().fallback(any(move |req: Request| {
        let (tx, upload_url, ws_url) = (tx.clone(), upload_url.clone(), ws_url.clone());
        async move {
            let (parts, body) = req.into_parts();
            let path = parts.uri.path().to_owned();
            let header = |name| {
                parts
                    .headers
                    .get(name)
                    .and_then(|h| h.to_str().ok())
                    .map(str::to_owned)
            };
            tx.send(Call {
                path: path.clone(),
                auth: header("authorization"),
                content_type: header("content-type").unwrap_or_default(),
                body: axum::body::to_bytes(body, 1_000_000).await.unwrap(),
            })
            .await
            .unwrap();
            Json(match path.as_str() {
                "/api/auth.test" => json!({"ok":true,"user_id":"UBOT","team_id":"TTEAM"}),
                "/api/apps.connections.open" => json!({"ok":true,"url":ws_url}),
                "/api/chat.postMessage" | "/api/chat.update" => {
                    json!({"ok":true,"ts":"1234567891.000001"})
                }
                "/api/files.getUploadURLExternal" => {
                    json!({"ok":true,"upload_url":upload_url,"file_id":"FFILE"})
                }
                "/api/files.completeUploadExternal" => json!({"ok":true,"files":[{"id":"FFILE"}]}),
                "/upload" => json!({}),
                _ => json!({"ok":false,"error":"unknown_method"}),
            })
        }
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, rx, server)
}

async fn next(rx: &mut mpsc::Receiver<Call>, path: &str) -> Call {
    let call = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(call.path, path);
    call
}

#[tokio::test]
async fn posts_updates_and_uploads_with_correct_thread_and_credentials() {
    let (base, mut calls, server) = http_fixture(None).await;
    let platform = Platform::new("slack", &base, "bot-fixture", "UBOT", "");
    let mut event = Event::web("UOWNER", "");
    event.platform = "slack".into();
    event.room = "DDM".into();
    let sink = PlatformSink::new(platform.clone(), event.clone());
    sink.emit(json!({"type":"response","text":"hello <!channel> & friends"}))
        .await
        .unwrap();
    let post = next(&mut calls, "/api/chat.postMessage").await;
    assert_eq!(post.auth.as_deref(), Some("Bearer bot-fixture"));
    let post: Value = serde_json::from_slice(&post.body).unwrap();
    assert_eq!(post["text"], "hello &lt;!channel&gt; &amp; friends");
    assert!(post.get("thread_ts").is_none());
    assert_eq!(post["unfurl_links"], false);

    event.thread = "1234567890.000001".into();
    let sink = PlatformSink::new(platform, event);
    sink.emit(json!({"type":"activity","activityId":"tool","message":"working"}))
        .await
        .unwrap();
    sink.emit(json!({"type":"activity_update","activityId":"tool","message":"done"}))
        .await
        .unwrap();
    let post: Value =
        serde_json::from_slice(&next(&mut calls, "/api/chat.postMessage").await.body).unwrap();
    assert_eq!(post["thread_ts"], "1234567890.000001");
    let update: Value =
        serde_json::from_slice(&next(&mut calls, "/api/chat.update").await.body).unwrap();
    assert_eq!(update["ts"], "1234567891.000001");

    sink.upload("report.txt", "text/plain", b"data".to_vec())
        .await
        .unwrap();
    let slot = next(&mut calls, "/api/files.getUploadURLExternal").await;
    assert!(
        slot.content_type
            .starts_with("application/x-www-form-urlencoded")
    );
    assert_eq!(slot.body, "filename=report.txt&length=4");
    let upload = next(&mut calls, "/upload").await;
    assert_eq!(upload.auth, None);
    assert_eq!(upload.body, "data");
    let complete: Value = serde_json::from_slice(
        &next(&mut calls, "/api/files.completeUploadExternal")
            .await
            .body,
    )
    .unwrap();
    assert_eq!(
        complete,
        json!({"files":[{"id":"FFILE","title":"report.txt"}],"channel_id":"DDM","thread_ts":"1234567890.000001"})
    );
    server.abort();
}

#[tokio::test]
async fn socket_mode_acks_and_reconnects_then_shuts_down() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let (dir, mut config) = fixture();
    config["rateLimitSeconds"] = 0.into();
    config["slack"]["allowedChannels"] = json!(["CALLOWED"]);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (base, mut calls, server) =
        http_fixture(Some(format!("ws://{}", listener.local_addr().unwrap()))).await;
    let bridge = Arc::new(
        Bridge::new(
            config,
            BTreeMap::from([("SLACK_APP_TOKEN".into(), "app-fixture".into())]),
            dir.path().join("sessions"),
        )
        .unwrap(),
    );
    let platform = Platform::new("slack", &base, "bot-fixture", "", "");
    let (stop, shutdown) = watch::channel(false);
    let task = tokio::spawn(platform.run(bridge, shutdown));
    tokio::time::timeout(Duration::from_secs(12), async {
        assert_eq!(next(&mut calls, "/api/auth.test").await.auth.as_deref(), Some("Bearer bot-fixture"));
        assert_eq!(next(&mut calls, "/api/apps.connections.open").await.auth.as_deref(), Some("Bearer app-fixture"));
        let mut socket = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0).await.unwrap();
        socket.send(Message::Text(json!({"type":"hello"}).to_string().into())).await.unwrap();
        socket.send(Message::Text(envelope(json!({"type":"message","channel_type":"im","channel":"DDM","user":"UOTHER","ts":"1234567890.000001","text":"ignored"})).to_string().into())).await.unwrap();
        let ack = socket.next().await.unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(ack.to_text().unwrap()).unwrap(), json!({"envelope_id":"fixture"}));
        let mut allowed = envelope(json!({"type":"message","channel_type":"im","channel":"DDM",
            "user":"UOWNER","ts":"1234567890.000002","text":"/help"}));
        allowed["envelope_id"] = json!("allowed");
        socket.send(Message::Text(allowed.to_string().into())).await.unwrap();
        let ack = socket.next().await.unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(ack.to_text().unwrap()).unwrap(), json!({"envelope_id":"allowed"}));
        let reply: Value = serde_json::from_slice(&next(&mut calls, "/api/chat.postMessage").await.body).unwrap();
        assert_eq!(reply["channel"], "DDM");
        assert!(reply["text"].as_str().unwrap().contains("Bridge commands"));
        assert!(reply.get("thread_ts").is_none());
        allowed["envelope_id"] = json!("retry");
        socket.send(Message::Text(allowed.to_string().into())).await.unwrap();
        let ack = socket.next().await.unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(ack.to_text().unwrap()).unwrap(), json!({"envelope_id":"retry"}));
        assert!(tokio::time::timeout(Duration::from_millis(150), calls.recv()).await.is_err());

        let mut unsafe_file = envelope(json!({"type":"message","channel_type":"im","channel":"DDM",
            "user":"UOWNER","ts":"1234567890.000003","subtype":"file_share","files":[{
                "name":"sample.txt","mimetype":"text/plain","size":4,
                "url_private_download":"https://files.slack.com.attacker.invalid/secret"
            }]}));
        unsafe_file["envelope_id"] = json!("unsafe_file");
        socket.send(Message::Text(unsafe_file.to_string().into())).await.unwrap();
        let ack = socket.next().await.unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(ack.to_text().unwrap()).unwrap(), json!({"envelope_id":"unsafe_file"}));
        let reply: Value = serde_json::from_slice(&next(&mut calls, "/api/chat.postMessage").await.body).unwrap();
        assert_eq!(reply["text"], "Attachment rejected: Unsafe Slack transport URL");

        for (channel, kind, ts) in [
            ("CBLOCKED", "channel", "1234567890.000004"),
            ("DDM", "im", "1234567890.000005"),
            ("CALLOWED", "channel", "1234567890.000006"),
        ] {
            let mut command = unsafe_file.clone();
            command["envelope_id"] = json!(channel);
            let event = &mut command["payload"]["event"];
            event["channel"] = json!(channel);
            event["channel_type"] = json!(kind);
            event["ts"] = json!(ts);
            event["text"] = json!("/config");
            socket.send(Message::Text(command.to_string().into())).await.unwrap();
            let ack = socket.next().await.unwrap().unwrap();
            assert_eq!(serde_json::from_str::<Value>(ack.to_text().unwrap()).unwrap(), json!({"envelope_id":channel}));
            if channel != "CBLOCKED" {
                let reply: Value = serde_json::from_slice(&next(&mut calls, "/api/chat.postMessage").await.body).unwrap();
                assert_eq!(reply["channel"], channel);
                assert_eq!(reply["text"], "Gateway settings are unavailable from this chat.");
            }
        }
        assert!(tokio::time::timeout(Duration::from_millis(150), calls.recv()).await.is_err());

        socket.send(Message::Text(json!({"type":"disconnect","reason":"refresh_requested"}).to_string().into())).await.unwrap();
        next(&mut calls, "/api/apps.connections.open").await;
        let mut socket = tokio_tungstenite::accept_async(listener.accept().await.unwrap().0).await.unwrap();
        socket.send(Message::Text(json!({"type":"hello"}).to_string().into())).await.unwrap();
        stop.send(true).unwrap();
        task.await.unwrap().unwrap();
    }).await.expect("Socket Mode did not acknowledge, reconnect, and shut down");
    server.abort();
}
