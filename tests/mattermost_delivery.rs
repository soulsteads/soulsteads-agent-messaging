use axum::{
    Json, Router,
    extract::{Request, State},
    routing::any,
};
use serde_json::{Value, json};
use soulsteads_messaging::{
    connectors::http::{Platform, PlatformSink},
    runtime::{Event, Sink},
};
use std::{future::IntoFuture, sync::Arc};
use tokio::sync::Mutex;
async fn endpoint(State(posts): State<Arc<Mutex<Vec<Value>>>>, request: Request) -> Json<Value> {
    let files = request.uri().path().ends_with("/files");
    let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
        .await
        .unwrap();
    if files {
        Json(json!({"file_infos":[{"id":"file-one"}]}))
    } else {
        posts
            .lock()
            .await
            .push(serde_json::from_slice(&bytes).unwrap());
        Json(json!({"id":"posted"}))
    }
}
async fn delivery(isolated: bool) -> Vec<Value> {
    let posts = Arc::new(Mutex::new(Vec::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .fallback(any(endpoint))
                .with_state(posts.clone()),
        )
        .into_future(),
    );
    let mut event = Event::web("channel", "");
    event.platform = "mattermost".into();
    event.room = "channel".into();
    event.thread = "root".into();
    let sink = PlatformSink::new(
        Platform::new("mattermost", &base, "fixture", "BOT", "bridge"),
        event,
    )
    .with_thread_isolation(isolated);
    sink.emit(json!({"type":"response","text":"reply"}))
        .await
        .unwrap();
    sink.emit(json!({"type":"error","message":"error"}))
        .await
        .unwrap();
    sink.emit(json!({"type":"notice","text":"> Permission denied"}))
        .await
        .unwrap();
    sink.upload("picture.png", "image/png", vec![1, 2, 3])
        .await
        .unwrap();
    let result = posts.lock().await.clone();
    server.abort();
    result
}
#[tokio::test]
async fn nonisolated_replies_errors_and_images_are_channel_posts() {
    let posts = delivery(false).await;
    assert_eq!(posts.len(), 4);
    for post in posts {
        assert!(
            post["root_id"].as_str().unwrap_or("").is_empty(),
            "unexpected thread root: {post}"
        );
    }
}
#[tokio::test]
async fn isolated_replies_errors_and_images_preserve_thread_root() {
    let posts = delivery(true).await;
    assert_eq!(posts.len(), 4);
    for post in posts {
        assert_eq!(post["root_id"], "root");
    }
}

#[cfg(unix)]
#[path = "fixtures/chat_shell.rs"]
mod chat_shell;

#[cfg(unix)]
#[tokio::test]
async fn backends_edit_one_shell_activity_post_in_the_originating_thread() {
    use soulsteads_messaging::{config, runtime::Bridge};
    for (backend, show_stdout, hide_preview) in [
        ("pi", None, false),
        ("opencode", None, false),
        ("codex", None, false),
        ("claude", None, false),
        ("opencode", Some(false), false),
        ("opencode", Some(true), false),
        ("opencode", Some(true), true),
    ] {
        let requests = Arc::new(Mutex::new(Vec::<Value>::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(any(
                |State(requests): State<Arc<Mutex<Vec<Value>>>>, request: Request| async move {
                    let path = request.uri().path().to_owned();
                    let method = request.method().as_str().to_owned();
                    let bytes = axum::body::to_bytes(request.into_body(), 1024 * 1024)
                        .await
                        .unwrap();
                    let body: Value = serde_json::from_slice(&bytes).unwrap();
                    let mut recorded = requests.lock().await;
                    recorded.push(json!({"path":path,"method":method,"body":body}));
                    let first_edit = method == "PUT"
                        && recorded.iter().filter(|r| r["method"] == "PUT").count() == 1;
                    // A failed update may have been applied; a second original
                    // post would be a duplicate. The next update must edit it.
                    let status = if first_edit {
                        axum::http::StatusCode::BAD_REQUEST
                    } else {
                        axum::http::StatusCode::OK
                    };
                    (status, Json(json!({"id":"existing-activity-post"})))
                },
            ))
            .with_state(requests.clone());
        let server = tokio::spawn(axum::serve(listener, app).into_future());
        let directory = tempfile::tempdir().unwrap();
        let mut tools = json!({});
        if let Some(show_stdout) = show_stdout {
            tools["showOutputFor"] = if show_stdout {
                json!(["bash"])
            } else {
                json!([])
            };
        }
        if hide_preview {
            tools["showCommandPreview"] = json!(false);
        }
        let config = config::load(
            &json!({
                "rateLimitSeconds":0, "toolMessages":tools, "sessionStorePath":directory.path().join("sessions.json"),
                "mattermost":{"respondToAllMessages":true, "allowedUsers":["human"]},
                "acp":chat_shell::acp(directory.path(), backend)
            })
            .to_string(),
            &Default::default(),
        )
        .unwrap();
        let bridge = Bridge::new(
            config,
            Default::default(),
            directory.path().join("workspace"),
        )
        .unwrap();
        let event = Event {
            platform: "mattermost".into(),
            room: "channel".into(),
            thread: "root".into(),
            id: "trigger".into(),
            user: "human".into(),
            text: chat_shell::PROMPT.into(),
            direct: false,
            mentioned: false,
            bot: false,
            images: vec![],
            reply_to: None,
        };
        let sink = PlatformSink::new(
            Platform::new("mattermost", &base, "fixture", "bot", "bridge"),
            event.clone(),
        );
        bridge.handle(event, &sink).await.unwrap();
        bridge.shutdown().await.unwrap();
        let sent = requests.lock().await;
        let posts = sent
            .iter()
            .filter(|r| r["method"] == "POST")
            .collect::<Vec<_>>();
        let edits = sent
            .iter()
            .filter(|r| r["method"] == "PUT")
            .collect::<Vec<_>>();
        let (stdout, posts): (Vec<_>, Vec<_>) = posts.into_iter().partition(|request| {
            request["body"]["message"] == "COMMANDSTDOUTSENTINELCOMMANDSTDERRSENTINEL"
        });
        assert_eq!(
            stdout.len(),
            usize::from(show_stdout == Some(true)),
            "{backend}: {sent:?}"
        );
        assert!(
            stdout
                .iter()
                .all(|request| request["body"]["root_id"] == "root")
        );
        assert_eq!(posts.len(), 2, "{backend}: {sent:?}");
        if hide_preview {
            assert!(sent.iter().all(|request| {
                !request["body"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("cargo test --locked"))
            }));
        }

        assert!(posts.iter().all(|r| r["body"]["root_id"] == "root"));
        assert!(
            posts[0]["body"]["message"].as_str().is_some_and(|text| text
                .starts_with("💻 **terminal**")
                || text.starts_with("📖 Reading")),
            "{backend}: {sent:?}"
        );
        assert!(
            !posts[1]["body"]["message"]
                .as_str()
                .unwrap()
                .contains("terminal**")
        );
        assert!(
            posts[1]["body"]["message"]
                .as_str()
                .unwrap()
                .contains(if backend != "opencode" {
                    "final shell fixture answer"
                } else {
                    "reply:chat-shell-activity"
                })
        );
        assert!(edits.len() >= 4);
        assert!(
            edits
                .iter()
                .all(|r| r["path"] == "/api/v4/posts/existing-activity-post/patch")
        );
        let message = edits.last().unwrap()["body"]["message"].as_str().unwrap();
        assert!(!message.contains("\n\n"), "{backend}: {message}");
        for (status, command) in [("completed", "cargo test --locked"), ("failed", "false")] {
            let label = format!("terminal** · {status}");
            let preview = format!("{label}\n```sh\n{command}\n```");
            assert!(message.contains(&label), "{backend}: {message}");
            assert_eq!(
                message.contains(&preview),
                !hide_preview,
                "{backend}: {message}"
            );
        }
        assert!(
            message.contains("terminal** · outcome unavailable"),
            "{backend}: {sent:?}"
        );
        assert_eq!(message.matches("💻").count(), 3, "{backend}: {message}");
        assert!(
            message.contains(r"📖 Reading fixture\-file\.txt"),
            "{backend}: {message}"
        );
        if std::env::var_os("SHELL_ACTIVITY_FIXTURE_EVIDENCE").is_some() {
            println!("MATTERMOST-{backend} {message:?}");
            println!("FINAL-{backend} {}", posts[1]["body"]["message"]);
        }
        assert!(
            !sent
                .iter()
                .any(|r| r.to_string().contains("fixture-literal-secret")
                    || r.to_string().contains("fixture-private-metadata")
                    || r.to_string().contains("/fixture/private"))
        );
        server.abort();
    }
}
