//! Bridge coverage for the owned OpenCode native REST/SSE adapter.
use async_trait::async_trait;
use serde_json::{Value, json};
use soulsteads_messaging::{config, runtime::{Bridge, Event, Sink}};
use std::{collections::BTreeMap, path::Path, sync::Arc, time::Duration};

struct Recorder(tokio::sync::mpsc::UnboundedSender<Value>);

#[async_trait]
impl Sink for Recorder {
    async fn emit(&self, event: Value) -> anyhow::Result<()> {
        self.0.send(event).map_err(anyhow::Error::from)
    }
}
fn start(bridge: Arc<Bridge>, prompt: &str) -> (tokio::task::JoinHandle<anyhow::Result<()>>, tokio::sync::mpsc::UnboundedReceiver<Value>) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut event = Event::web("native-api-driver", prompt);
    event.id = prompt.to_owned();
    (tokio::spawn(async move { bridge.handle_web(event, &Recorder(tx)).await }), rx)
}
async fn send(bridge: Arc<Bridge>, prompt: &str) -> Vec<Value> {
    let (task, mut rx) = start(bridge, prompt);
    let mut events = Vec::new();
    while let Some(event) = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap() {
        events.push(event);
    }
    task.await.unwrap().unwrap();
    events
}

async fn wait_for_file(path: &Path) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !path.is_file() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("native fixture did not reach its durable marker");
}

fn event_text(events: &[Value]) -> String {
    events
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn position(trace: &str, expected: &str) -> usize {
    trace
        .find(expected)
        .unwrap_or_else(|| panic!("missing {expected:?} from Bridge sink trace: {trace}"))
}

fn native_state(root: &Path) -> Value {
    serde_json::from_slice(
        &std::fs::read(root.join("native-state.json"))
            .expect("fixture must persist native durable state"),
    )
    .expect("fixture durable state must be JSON")
}

#[tokio::test]
async fn bridge_drives_owned_native_rest_sse_prompt_compaction_and_advertised_command() {
    let root = tempfile::tempdir().expect("temporary native root");
    for path in [
        "home",
        "tmp",
        "xdg-config",
        "xdg-cache",
        "xdg-data",
        "workspace",
    ] {
        std::fs::create_dir(root.path().join(path)).expect("isolated native directory");
    }
    let configuration = config::load(
        &json!({
            "rateLimitSeconds": 0,
            "sessionStorePath": root.path().join("store.json"),
            "toolMessages": {"mode":"hermes","showArguments":true,"showOutputFor":["bash"]},
            "acp": {
                "transport": "native",
                "command": "/usr/bin/python3",
                "args": [concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/native_api.py")],
                "env": {
                    "NATIVE_FIXTURE_ROOT": root.path(),
                    "HOME": root.path().join("home"),
                    "TMPDIR": root.path().join("tmp"),
                    "XDG_CONFIG_HOME": root.path().join("xdg-config"),
                    "XDG_CACHE_HOME": root.path().join("xdg-cache"),
                    "XDG_DATA_HOME": root.path().join("xdg-data"),
                    "PATH": "/usr/bin:/bin"
                }
            },
            "web": {"allowedOrigins":["http://127.0.0.1"]}
        })
        .to_string(),
        &BTreeMap::new(),
    )
    .expect("native configuration must load");
    let bridge = Arc::new(
        Bridge::new(
            configuration.clone(),
            BTreeMap::new(),
            root.path().join("workspace"),
        )
        .expect("bridge must start"),
    );
    let (task, mut rx) = start(bridge.clone(), "terminal-output");
    wait_for_file(&root.path().join("started")).await;
    assert!(
        !root.path().join("release").exists(),
        "fixture must still be held before the prompt release"
    );
    let mut prompt = tokio::time::timeout(Duration::from_secs(5), async {
        let mut events = Vec::new();
        loop {
            let event = rx.recv().await.expect("bridge prompt still in progress");
            assert!(
                !matches!(
                    event["type"].as_str(),
                    Some("error" | "prompt_end" | "done")
                ),
                "native terminal is still held: {event:?}"
            );
            let last_tool_output = event.to_string().contains("native-output-2");
            events.push(event);
            if last_tool_output {
                return events;
            }
        }
    })
    .await
    .expect("native tool output must reach recording Sink before terminal release");
    std::fs::write(root.path().join("release"), "release")
        .expect("release the basic native prompt");
    while let Some(event) = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap() {
        prompt.push(event);
    }
    task.await.unwrap().unwrap();
    let prompt_trace = event_text(&prompt);
    let mut prior = 0;
    for expected in [
        "native-command-0",
        "native-output-0",
        "native-command-1",
        "native-output-1",
        "native-command-2",
        "native-output-2",
        "reply:terminal-output",
    ] {
        let next = position(&prompt_trace, expected);
        assert!(
            next >= prior,
            "{expected} is out of terminal order: {prompt_trace}"
        );
        prior = next;
    }
    assert!(
        prompt
            .iter()
            .any(|event| event["type"] == "prompt_end" && event["failed"] == false),
        "native prompt must have a successful public terminal receipt: {prompt:?}"
    );

    let compact = send(bridge.clone(), "/compact").await;
    assert!(
        compact.iter().all(|event| event["type"] != "error"
            && !(event["type"] == "session_state" && event["state"] == "stale-invalidated")),
        "confirmed compaction must preserve the session: {compact:?}"
    );
    assert!(
        event_text(&compact).contains("Context compacted"),
        "confirmed compaction must acknowledge success: {compact:?}"
    );
    assert!(
        compact
            .iter()
            .any(|event| event["type"] == "prompt_end" && event["failed"] == false),
        "native compaction must finish on the Bridge sink: {compact:?}"
    );
    let command = send(bridge.clone(), "/fixture argument").await;
    assert!(
        event_text(&command).contains("reply:argument"),
        "advertised native command must return its fixture result: {command:?}"
    );
    assert!(
        command
            .iter()
            .any(|event| event["type"] == "prompt_end" && event["failed"] == false),
        "advertised command must have a successful public terminal receipt: {command:?}"
    );

    bridge
        .shutdown()
        .await
        .expect("owned native bridge shutdown");

    let state = native_state(root.path());
    let session = state["sessions"]
        .as_object()
        .expect("fixture sessions object")
        .values()
        .next()
        .expect("one fixture session");
    assert_eq!(
        session["submissions"], 1,
        "basic prompt must not be replayed"
    );
    assert_eq!(
        session["compact"], true,
        "/compact must use native compact endpoint"
    );
    assert_eq!(
        session["command"], "fixture",
        "only advertised commands may be submitted"
    );
    assert_eq!(
        session["messages"]
            .as_array()
            .expect("fixture messages")
            .iter()
            .filter(|message| message["type"] == "user" && message["text"] == "terminal-output")
            .count(),
        1,
        "durable fixture history must contain exactly one public prompt"
    );
}
