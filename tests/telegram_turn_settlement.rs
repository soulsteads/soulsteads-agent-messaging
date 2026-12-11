use async_trait::async_trait;
use serde_json::{Value, json};
use soulsteads_messaging::{
    config,
    runtime::{Bridge, Event, Sink},
};
use std::{collections::BTreeMap, path::Path, sync::Arc};
use tokio::sync::Mutex;

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<Value>>>);

#[async_trait]
impl Sink for Recorder {
    async fn emit(&self, event: Value) -> anyhow::Result<()> {
        self.0.lock().await.push(event);
        Ok(())
    }
}

fn configuration(directory: &Path) -> Value {
    let script = directory.join("script.json");
    std::fs::write(
        &script,
        json!([{"text":"Shipment A has been counted. Shipment B still needs","stopReason":"cancelled"}]).to_string(),
    )
    .unwrap();
    config::load(
        &json!({
            "rateLimitSeconds":0,
            "sessionStorePath":directory.join("store.json"),
            "acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],"env":{
                "ACP_FIXTURE_MATRIX_SCRIPT":script,
                "ACP_FIXTURE_MATRIX_COUNTER":directory.join("counter")
            }},
            "telegram":{"respondToAllMessages":true},
            "toolMessages":{"mode":"off"}
        })
        .to_string(),
        &BTreeMap::new(),
    )
    .unwrap()
}

#[tokio::test]
async fn telegram_cancelled_turn_labels_partial_text_and_reports_terminal_cancellation() {
    let directory = tempfile::tempdir().unwrap();
    let bridge = Bridge::new(
        configuration(directory.path()),
        BTreeMap::new(),
        directory.path().join("sessions"),
    )
    .unwrap();
    let sink = Recorder::default();
    let mut event = Event::web("topic", "summarize the handoff");
    event.platform = "telegram".into();
    event.room = "-100123".into();
    event.thread = "42".into();
    event.id = "message-1".into();
    event.user = "7".into();
    bridge.handle(event, &sink).await.unwrap();

    let output = sink.0.lock().await;
    let response = output
        .iter()
        .find(|event| event["type"] == "response")
        .expect("Telegram terminal response");
    assert_eq!(
        response["text"],
        "Partial response (cancelled): Shipment A has been counted. Shipment B still needs\nRequest cancelled."
    );
    assert!(!output.iter().any(|event| {
        event["type"] == "response"
            && event["text"] == "Shipment A has been counted. Shipment B still needs"
    }));
    drop(output);
    bridge.shutdown().await.unwrap();
}
