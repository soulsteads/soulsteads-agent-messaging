use async_trait::async_trait;
use serde_json::{Value, json};
use soulsteads_messaging::{
    config,
    runtime::{Bridge, Event, Sink},
};
use std::collections::BTreeMap;
use tokio::sync::Mutex;

#[derive(Default)]
struct Recorder(Mutex<Vec<Value>>, bool);
#[async_trait]
impl Sink for Recorder {
    fn preserve_established_web_session(&self) -> bool {
        self.1
    }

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
    let sink = Recorder(Mutex::default(), true);
    let expected = [
        ("Remember mango", "I remembered mango.", false),
        (
            "Attempt a silent followup",
            "Your current session was kept; the message was not resent.",
            true,
        ),
        ("Recall the original marker", "The marker is mango.", false),
    ];
    for (index, (text, visible, error)) in expected.into_iter().enumerate() {
        let mut event = Event::web("browser-context", text);
        event.id = format!("request-{index}");
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), bridge.handle_web(event, &sink)).await?;
        let events = std::mem::take(&mut *sink.0.lock().await);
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
    bridge.shutdown().await?;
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
