use async_trait::async_trait;
use serde_json::{Value, json};
use soulsteads_messaging::{
    config,
    runtime::{Bridge, Event, Sink},
};
use std::{collections::BTreeMap, time::Duration};
use tokio::sync::Mutex;

#[derive(Default)]
struct Recorder(Mutex<Vec<Value>>);
#[async_trait]
impl Sink for Recorder {
    async fn emit(&self, value: Value) -> anyhow::Result<()> {
        self.0.lock().await.push(value);
        Ok(())
    }
    fn preserve_established_web_session(&self) -> bool {
        true
    }

    async fn upload(&self, name: &str, mime: &str, bytes: Vec<u8>) -> anyhow::Result<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        self.emit(json!({
            "type": "image",
            "mimeType": mime,
            "data": STANDARD.encode(bytes),
            "alt": name
        }))
        .await
    }
}

async fn record_turn(bridge: &Bridge, text: &str) -> Vec<Value> {
    let recorder = Recorder::default();
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        bridge.handle_web(Event::web("runtime-contract", text), &recorder),
    )
    .await
    .expect("bridge turn timed out");
    let events = recorder.0.into_inner();
    assert_eq!(events.last().expect("bridge events")["type"], "done");
    events
}

fn configuration(path: &std::path::Path) -> Value {
    config::load(&json!({"rateLimitSeconds":0,"sessionStorePath":path.join("store.json"),"acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[]}}).to_string(), &BTreeMap::new()).unwrap()
}

#[tokio::test]
async fn runtime_stream_media_errors_and_commands_keep_turn_boundaries() {
    use base64::Engine;
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1, 1)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    let data = base64::engine::general_purpose::STANDARD.encode(bytes.into_inner());
    let image_update = json!({"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"image","mimeType":"image/png","data":data}}});
    let script = directory.path().join("script.json");
    std::fs::write(&script, json!([
        {"updates":[
            {"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"first "}}},
            {"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"answer"}}}
        ],"stopReason":"end_turn"},
        {"text":"second answer","stopReason":"end_turn"},
        {"updates":[image_update.clone()],"text":"mixed answer","stopReason":"end_turn"},
        {"updates":[image_update],"stopReason":"end_turn"},
        // An established Web session sends the empty prompt once.
        {"stopReason":"end_turn"},
        {"error":true},
        {"text":"recovered answer","stopReason":"end_turn"}
    ]).to_string()).unwrap();
    let mut config = configuration(directory.path());
    config["acp"]["env"] = json!({"ACP_FIXTURE_MATRIX_SCRIPT":script,"ACP_FIXTURE_MATRIX_COUNTER":directory.path().join("counter")});
    let bridge = Bridge::new(config, BTreeMap::new(), directory.path().join("sessions")).unwrap();
    for (input, expected, images, command) in [
        ("first", "first answer", 0, false),
        ("/status", "", 0, true),
        ("second", "second answer", 0, false),
        ("mixed", "mixed answer", 1, false),
        ("image only", "", 1, false),
        ("empty", "", 0, false),
        ("error", "", 0, false),
        ("recovery", "recovered answer", 0, false),
        ("/status", "", 0, true),
    ] {
        let events = record_turn(&bridge, input).await;
        let responses = events
            .iter()
            .filter(|item| item["type"] == "response")
            .collect::<Vec<_>>();
        let chunks = events
            .iter()
            .filter(|item| item["type"] == "chunk")
            .filter_map(|item| item["text"].as_str())
            .collect::<String>();
        assert_eq!(
            events.iter().filter(|item| item["type"] == "image").count(),
            images,
            "{input}"
        );
        if command {
            assert_eq!(responses.len(), 1);
            assert!(chunks.is_empty());
            assert!(!responses[0]["text"].as_str().unwrap().is_empty());
        } else if input == "error" || input == "empty" {
            assert!(events.iter().any(|item| item["type"] == "error"));
            if input == "empty" {
                assert!(events.iter().all(|item| {
                    item["type"] != "session_state" || item["state"] != "stale-invalidated"
                }));
                assert!(events.iter().any(|item| {
                    item["type"] == "error"
                        && item["message"]
                            == "The agent returned no usable reply. Your current session was kept; the message was not resent."
                }));
                assert!(responses.is_empty());
                assert_eq!(
                    std::fs::read_to_string(directory.path().join("counter")).unwrap(),
                    "5"
                );
            }
            assert!(
                events
                    .iter()
                    .any(|item| item["type"] == "prompt_end" && item["failed"] == true)
            );
        } else if !chunks.is_empty() {
            assert_eq!(chunks, expected);
            // The bridge may provide the authoritative final text in addition
            // to chunks. The connector controls its own presentation dedup.
            assert!(responses.len() <= 1, "{input}");
            if let Some(response) = responses.first() {
                assert_eq!(response["text"], expected, "{input}");
            }
        } else if images > 0 && expected.is_empty() {
            assert!(responses.len() <= 1, "{input}");
            assert!(responses.iter().all(|event| event["text"] == ""), "{input}");
        } else {
            assert_eq!(responses.len(), 1);
            assert_eq!(responses[0]["text"], expected);
        }
    }
    assert_eq!(
        std::fs::read_to_string(directory.path().join("counter")).unwrap(),
        "7"
    );
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn runtime_upload_preserves_inline_bytes_alt_and_prompt_end_model() {
    use base64::Engine;
    let directory = tempfile::tempdir().unwrap();
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1, 1)
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    let data = base64::engine::general_purpose::STANDARD.encode(bytes.into_inner());
    let script = directory.path().join("script.json");
    std::fs::write(&script, json!([{"updates":[{"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"image","mimeType":"image/png","data":data,"alt":"Source caption"}}}],"text":"after image","stopReason":"end_turn"}]).to_string()).unwrap();
    let mut config = configuration(directory.path());
    config["acp"]["env"] = json!({"ACP_FIXTURE_MATRIX_SCRIPT":script,"ACP_FIXTURE_MATRIX_COUNTER":directory.path().join("counter")});
    let bridge = Bridge::new(config, BTreeMap::new(), directory.path().join("sessions")).unwrap();
    let events = record_turn(&bridge, "hello").await;
    let images = events
        .iter()
        .filter(|item| item["type"] == "image")
        .collect::<Vec<_>>();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0]["data"], data);
    assert_eq!(images[0]["alt"], "Source caption");
    let uploaded = events
        .iter()
        .position(|item| item["type"] == "image")
        .unwrap();
    let chunk = events
        .iter()
        .position(|item| matches!(item["type"].as_str(), Some("chunk" | "response")))
        .unwrap();
    assert!(uploaded < chunk);
    assert!(events.iter().any(|item| item["type"] == "prompt_end"
        && item["model"] == "one"
        && item["uploadedImages"] == 1
        && item["uploadedMedia"] == 1
        && item["uploadFailures"] == 0
        && item["usableOutput"] == true
        && item["deliveryFailed"] == false));
    bridge.shutdown().await.unwrap();
}
#[tokio::test]
async fn shared_runtime_uses_real_acp_and_authorization_dedup() {
    let directory = tempfile::tempdir().unwrap();
    let mut config = configuration(directory.path());
    config["matrix"]["allowedUsers"] = json!(["allowed"]);
    let bridge = Bridge::new(config, BTreeMap::new(), directory.path().join("sessions")).unwrap();
    let recorder = Recorder::default();
    let mut event = Event::web("allowed", "!oc hello");
    event.platform = "matrix".into();
    event.id = "first".into();
    event.direct = false;
    bridge.handle(event.clone(), &recorder).await.unwrap();
    assert!(
        recorder
            .0
            .lock()
            .await
            .iter()
            .any(|item| item["type"] == "response" && item["text"] == "hello world")
    );
    let count = recorder.0.lock().await.len();
    bridge.handle(event.clone(), &recorder).await.unwrap();
    assert_eq!(recorder.0.lock().await.len(), count);
    event.user = "denied".into();
    event.id = "other".into();
    bridge.handle(event, &recorder).await.unwrap();
    assert_eq!(recorder.0.lock().await.len(), count);
    bridge.shutdown().await.unwrap();
}
