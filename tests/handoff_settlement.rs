use async_trait::async_trait;
use serde_json::{Value, json};
use soulsteads_messaging::{
    config,
    runtime::{Bridge, Event, Sink},
};
use std::{collections::BTreeMap, time::Duration};
use tokio::sync::{Mutex, Notify};
#[derive(Default)]
struct Capture(Mutex<Vec<Value>>);
#[async_trait]
impl Sink for Capture {
    async fn emit(&self, event: Value) -> anyhow::Result<()> {
        self.0.lock().await.push(event);
        Ok(())
    }
}
#[derive(Default)]
struct Gate {
    entered: Notify,
    release: Notify,
}
#[async_trait]
impl Sink for Gate {
    async fn emit(&self, event: Value) -> anyhow::Result<()> {
        if event["type"] == "response" {
            self.entered.notify_one();
            self.release.notified().await;
        }
        Ok(())
    }
}
fn event(id: &str, text: &str) -> Event {
    Event {
        platform: "matrix".into(),
        room: "!room:local".into(),
        thread: "$fixture".into(),
        id: id.into(),
        reply_to: None,
        user: "@owner:local".into(),
        text: text.into(),
        direct: false,
        mentioned: false,
        bot: false,
        images: vec![],
    }
}
#[tokio::test]
async fn exclusive_matrix_handoff_remains_held_through_reply_delivery() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let cfg=config::load(&json!({"rateLimitSeconds":0,"sessionStorePath":root.join("store.json"),"matrix":{"respondToAllMessages":true,"threadIsolation":true,"allowedUsers":["@owner:local"]},"acp":{"defaultBackend":"pi","backends":{"pi":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],"transport":"acp"},"codex":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],"transport":"acp","env":{"ACP_FIXTURE_RPC_AUDIT":root.join("audit")}}}}}).to_string(),&BTreeMap::new())?;
    let bridge = Bridge::new(cfg, BTreeMap::new(), root.join("sessions"))?;
    let sink = Capture::default();
    let gate = Gate::default();
    bridge.handle(event("seed", "Seed"), &sink).await?;
    bridge
        .handle(event("queue", "/backend codex --carry"), &sink)
        .await?;
    let mut first = Box::pin(bridge.handle(event("carry", "First target message"), &gate));
    tokio::time::timeout(Duration::from_secs(5),async {tokio::select!{_ = gate.entered.notified()=>{},result = &mut first=>panic!("did not hold reply: {result:?}")}}).await?;
    let follow = tokio::time::timeout(
        Duration::from_secs(2),
        bridge.handle(event("next", "Competing followup"), &sink),
    )
    .await;
    // Neither a separate conversation nor cancellation controls should be
    // forced to wait behind this conversation's settled target reply.
    let mut other = event("other", "Other conversation ordinary prompt");
    other.thread = "$other".into();
    let other_sink = Capture::default();
    tokio::time::timeout(Duration::from_secs(2), bridge.handle(other, &other_sink)).await??;
    tokio::time::timeout(
        Duration::from_secs(2),
        bridge.handle(event("cancel", "/cancel"), &sink),
    )
    .await??;
    let events = sink.0.lock().await.clone();
    assert!(events.iter().any(|e| {
        e["text"]
            .as_str()
            .is_some_and(|t| t.contains("Your message did not run; please retry"))
    }));
    assert!(events.iter().any(|e| e["text"] == "Context handoff is settling and is no longer cancellable. Wait for its final outcome."));
    assert!(
        other_sink
            .0
            .lock()
            .await
            .iter()
            .any(|e| e["text"] == "hello world")
    );
    let calls = std::fs::read_to_string(root.join("audit"))?
        .lines()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|s| s["method"] == "session/prompt")
        .count();
    gate.release.notify_one();
    first.await?;
    follow??;
    bridge
        .handle(event("retry", "Retry after target settlement"), &sink)
        .await?;
    let target_calls = std::fs::read_to_string(root.join("audit"))?
        .lines()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .collect::<Vec<_>>();
    assert_eq!(
        target_calls
            .iter()
            .filter(|s| s["method"] == "session/prompt")
            .count(),
        2
    );
    assert!(!target_calls.iter().any(|s| s["method"] == "session/cancel"));
    assert_eq!(
        bridge.selected("matrix", &bridge.context(&event("retry", "")))?,
        "codex"
    );
    bridge.shutdown().await?;
    assert_eq!(
        calls, 1,
        "a second prompt ran during exclusive handoff delivery"
    );
    Ok(())
}
