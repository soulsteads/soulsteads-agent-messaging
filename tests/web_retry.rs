use async_trait::async_trait;
use serde_json::{Value, json};
use soulsteads_messaging::{
    config,
    runtime::{Bridge, Event, Sink},
};
use std::collections::BTreeMap;
use tokio::sync::Mutex;

#[derive(Default)]
struct Recorder(Mutex<Vec<Value>>);
#[async_trait]
impl Sink for Recorder {
    async fn emit(&self, event: Value) -> anyhow::Result<()> {
        self.0.lock().await.push(event);
        Ok(())
    }
}

#[tokio::test]
async fn web_empty_response_retries_once_with_a_fresh_client_and_session() {
    let root = tempfile::tempdir().unwrap();
    let cfg = config::load(&json!({"rateLimitSeconds":0,
        "sessionStorePath":root.path().join("store.json"),
        "acp":{"command":"/usr/bin/python3","args":[concat!(env!("CARGO_MANIFEST_DIR"),"/tests/fixtures/web-retry-peer.py")],
            "env":{"WEB_RETRY_AUDIT":root.path().join("rpc.jsonl"),"WEB_RETRY_COUNTER":root.path().join("counter")}}
    }).to_string(), &BTreeMap::new()).unwrap();
    let bridge = Bridge::new(cfg, BTreeMap::new(), root.path().join("sessions")).unwrap();
    let sink = Recorder::default();
    let result = bridge
        .handle_web(
            Event {
                platform: "web".into(),
                room: "browser-fixture".into(),
                thread: String::new(),
                id: "request-one".into(),
                user: "browser-fixture".into(),
                text: "query".into(),
                direct: true,
                mentioned: false,
                bot: false,
                images: vec![],
                reply_to: None,
            },
            &sink,
        )
        .await;
    bridge.shutdown().await.unwrap();
    result.unwrap();
    let audit: Vec<Value> = std::fs::read_to_string(root.path().join("rpc.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let events = sink.0.lock().await;
    assert_eq!(
        audit
            .iter()
            .filter(|value| value["method"] == "session/prompt")
            .count(),
        2,
        "Source retries a side-effect-free empty response once; events={events:?}; audit={audit:?}"
    );
    assert_eq!(
        audit
            .iter()
            .filter(|value| value["method"] == "initialize")
            .count(),
        2,
        "Retry must use a fresh ACP client"
    );
    assert_eq!(
        audit
            .iter()
            .filter(|value| value["method"] == "session/new")
            .count(),
        2,
        "Retry must create a fresh session"
    );
    assert!(
        events
            .iter()
            .any(|value| value["text"] == "recovered answer"),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|value| value["type"] == "error"),
        "{events:?}"
    );
}

#[tokio::test]
async fn established_browser_chat_keeps_its_binding_after_an_empty_reply() -> anyhow::Result<()> {
    use futures_util::{SinkExt, StreamExt};
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
    let root = tempfile::tempdir()?;
    let audit = root.path().join("audit.jsonl");
    let script = root.path().join("script.json");
    std::fs::write(
        &script,
        json!([
            {"text":"I remembered mango.", "stopReason":"end_turn"},
            {"stopReason":"end_turn"},
            {"text":"The marker is mango.", "stopReason":"end_turn"}
        ])
        .to_string(),
    )?;
    let cfg = config::load(&json!({
        "rateLimitSeconds":0,"sessionStorePath":root.path().join("store.json"),
        "acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],
            "env":{"ACP_FIXTURE_MATRIX_SCRIPT":script,"ACP_FIXTURE_MATRIX_COUNTER":root.path().join("counter"),"ACP_FIXTURE_RPC_AUDIT":audit}}
    }).to_string(), &BTreeMap::new())?;
    let bridge = std::sync::Arc::new(Bridge::new(
        cfg,
        BTreeMap::new(),
        root.path().join("sessions"),
    )?);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let origin = format!("http://{address}");
    let router =
        soulsteads_messaging::web::router(bridge.clone(), json!({"allowedOrigins":[origin]}));
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let mut request =
        format!("ws://{address}/ws?clientId=browser-context").into_client_request()?;
    request.headers_mut().insert("Origin", origin.parse()?);
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await?;
    let expected = [
        ("Remember mango", "I remembered mango.", false),
        (
            "Attempt a silent followup",
            "Your current session was kept; the message was not resent.",
            true,
        ),
        ("Recall the original marker", "The marker is mango.", false),
    ];
    for (text, visible, error) in expected {
        socket
            .send(Message::Text(
                json!({"type":"message","text":text}).to_string().into(),
            ))
            .await?;
        let events = tokio::time::timeout(Duration::from_secs(5), async {
            let mut events: Vec<Value> = Vec::new();
            while let Some(frame) = socket.next().await {
                let frame = frame?;
                if frame.is_text() {
                    let event: Value = serde_json::from_str(frame.to_text()?)?;
                    if event["type"] == "done" {
                        return Ok::<_, anyhow::Error>(events);
                    }
                    events.push(event);
                }
            }
            anyhow::bail!("no done frame")
        })
        .await??;
        let chunks = events
            .iter()
            .filter(|e| e["type"] == "chunk")
            .filter_map(|e| e["text"].as_str())
            .collect::<String>();
        let diagnostics: Vec<_> = events
            .iter()
            .filter(|e| e["type"] == "error")
            .filter_map(|e| e["message"].as_str())
            .collect();
        if error {
            assert!(
                diagnostics.iter().any(|v| v.contains(visible)),
                "{events:?}"
            );
            assert!(chunks.is_empty(), "{chunks}");
        } else {
            assert!(chunks.contains(visible), "{events:?}");
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
        }
        assert!(
            !events
                .iter()
                .any(|e| e["type"] == "session_state" && e["state"] == "stale-invalidated")
        );
    }
    socket.close(None).await?;
    bridge.shutdown().await?;
    server.abort();
    let records: Vec<Value> = std::fs::read_to_string(audit)?
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        records
            .iter()
            .filter(|row| row["method"] == "session/new")
            .count(),
        1
    );
    let prompts: Vec<_> = records
        .iter()
        .filter(|row| row["method"] == "session/prompt")
        .collect();
    assert_eq!(prompts.len(), 3, "{prompts:?}");
    assert!(
        prompts
            .iter()
            .all(|row| row["params"]["sessionId"] == prompts[0]["params"]["sessionId"])
    );
    Ok(())
}
