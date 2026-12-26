use async_trait::async_trait;
use serde_json::{Value, json};
use soulsteads_messaging::{
    config,
    connectors::http::Platform,
    runtime::{Bridge, Sink},
};
use std::{collections::BTreeMap, path::Path};
use tokio::sync::Mutex;

const BACKENDS: [&str; 6] = ["opencode", "pi", "codex", "claude", "copilot", "soulsteads"];

#[derive(Default)]
struct Capture(Mutex<Vec<Value>>);

#[derive(Default)]
struct StatusGate {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

#[async_trait]
impl Sink for StatusGate {
    async fn emit(&self, event: Value) -> anyhow::Result<()> {
        if event["type"] == "response" {
            self.entered.notify_one();
            self.release.notified().await;
        }
        Ok(())
    }
}

#[tokio::test]
async fn cancel_beats_dispatch_while_status_owns_the_conversation() -> anyhow::Result<()> {
    use std::{future::Future, task::Poll, time::Duration};
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let bridge = setup(root, "pi", 0.25);
    let sink = Capture::default();
    let gate = StatusGate::default();
    let cooldown = Duration::from_millis(300);
    send(
        &bridge,
        &sink,
        "seed",
        "",
        "!agent Remember the test marker",
    )
    .await?;
    tokio::time::sleep(cooldown).await;
    send(
        &bridge,
        &sink,
        "queue",
        "seed",
        "!agent /backend codex --carry",
    )
    .await?;
    tokio::time::sleep(cooldown).await;
    let mut status = std::pin::pin!(send(&bridge, &gate, "status", "seed", "!agent /status"));
    tokio::select! {
        _ = gate.entered.notified() => {},
        result = &mut status => panic!("status did not wait at the reply gate: {result:?}"),
    }
    tokio::time::sleep(cooldown).await;
    let mut next = std::pin::pin!(send(&bridge, &sink, "next", "seed", "!agent Continue"));
    std::future::poll_fn(|cx| {
        assert!(matches!(next.as_mut().poll(cx), Poll::Pending));
        Poll::Ready(())
    })
    .await;
    let unrelated = platform()
        .prepare(&bridge, &post("rate", "seed", "!agent Other text"))
        .await?;
    let cancel = tokio::time::timeout(
        Duration::from_secs(2),
        send(&bridge, &sink, "cancel", "seed", "!agent /cancel"),
    )
    .await;
    gate.release.notify_one();
    status.await?;
    next.await?;
    cancel??;
    assert!(unrelated.is_none(), "the ordinary cooldown was not active");
    assert_eq!(bridge.selected("mattermost", "channel:seed")?, "pi");
    assert!(
        !audit(root, "codex")
            .iter()
            .any(|entry| entry["method"] == "session/prompt")
    );
    assert_eq!(
        audit(root, "pi")
            .iter()
            .filter(|entry| entry["method"] == "session/prompt")
            .count(),
        1
    );
    bridge.shutdown().await
}

#[tokio::test]
async fn cancel_can_reach_the_queue_before_its_chat_acknowledgement_returns() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let bridge = setup(root, "pi", 0.0);
    let sink = Capture::default();
    let gate = StatusGate::default();
    send(&bridge, &sink, "seed", "", "!agent Remember this").await?;
    let baseline = std::fs::read(root.join("store.json"))?;
    let mut queue = std::pin::pin!(send(&bridge, &gate, "queue", "seed", "!agent /backend codex --carry"));
    tokio::select! {
        _ = gate.entered.notified() => {},
        result = &mut queue => panic!("queue did not wait on its chat acknowledgement: {result:?}"),
    }
    let cancel = tokio::time::timeout(std::time::Duration::from_secs(1),
        send(&bridge, &sink, "cancel", "seed", "!agent /cancel")).await;
    gate.release.notify_one();
    queue.await?;
    let cancelled = sink.0.lock().await.iter().any(|event| event["text"] == "Queued context handoff cancelled.");
    let unchanged = baseline == std::fs::read(root.join("store.json"))?;
    send(&bridge, &sink, "next", "seed", "!agent Continue on the source").await?;
    bridge.shutdown().await?;
    assert!(cancel.is_ok() && cancelled, "cancel missed the already announced queue");
    cancel??;
    assert!(unchanged);
    assert!(audit(root, "codex").is_empty());
    Ok(())
}

#[async_trait]
impl Sink for Capture {
    async fn emit(&self, event: Value) -> anyhow::Result<()> {
        self.0.lock().await.push(event);
        Ok(())
    }
}

fn setup(root: &Path, source: &str, rate: f64) -> Bridge {
    let backends = BACKENDS
        .into_iter()
        .map(|name| {
            (
                name,
                json!({
                    "command": env!("CARGO_BIN_EXE_acp-fixture"), "args": [], "transport": "acp",
                    "env": { "ACP_FIXTURE_RPC_AUDIT": root.join(format!("{name}.jsonl")) }
                }),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let config = config::load(&json!({
        "trigger": "!agent", "rateLimitSeconds": rate, "sessionStorePath": root.join("store.json"),
        "mattermost": {"allowedChannels": ["channel"], "allowedUsers": ["owner"],
            "threadIsolation": true, "respondToThreadReplies": true, "backendContextHandoff": true},
        "acp": {"defaultBackend": source, "backends": backends}
    }).to_string(), &BTreeMap::new()).unwrap();
    Bridge::new(config, BTreeMap::new(), root.join("sessions")).unwrap()
}

fn platform() -> Platform {
    Platform::new(
        "mattermost",
        "http://127.0.0.1:9",
        "fixture",
        "BOT",
        "bridge",
    )
}

fn post(id: &str, thread: &str, text: &str) -> Value {
    json!({"event":"posted","data":{"post":json!({"id":id,"root_id":thread,
        "channel_id":"channel","user_id":"owner","message":text}).to_string(),"channel_type":"P"}})
}

async fn send(
    bridge: &Bridge,
    sink: &dyn Sink,
    id: &str,
    thread: &str,
    text: &str,
) -> anyhow::Result<()> {
    let event = platform()
        .prepare(bridge, &post(id, thread, text))
        .await?
        .expect("admitted fixture post");
    bridge.handle(event, sink).await
}

fn audit(root: &Path, backend: &str) -> Vec<Value> {
    let path = root.join(format!("{backend}.jsonl"));
    match std::fs::read_to_string(path) {
        Ok(log) => log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(error) => panic!("trace unavailable: {error}"),
    }
}

async fn transfer(source: &str, target: &str) -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let bridge = setup(root, source, 0.0);
    let sink = Capture::default();
    send(
        &bridge,
        &sink,
        "seed",
        "",
        "!agent Keep the marker juniper-vault-83",
    )
    .await?;
    let original = std::fs::read(root.join("store.json"))?;
    send(
        &bridge,
        &sink,
        "queue",
        "seed",
        &format!("!agent /backend {target} --carry"),
    )
    .await?;
    assert_eq!(std::fs::read(root.join("store.json"))?, original);
    assert!(audit(root, target).is_empty());
    send(
        &bridge,
        &sink,
        "other",
        "",
        "!agent Keep unrelated-branch-49",
    )
    .await?;
    assert!(audit(root, target).is_empty());
    send(&bridge, &sink, "next", "seed", "Continue from there").await?;
    assert_eq!(bridge.selected("mattermost", "channel:seed")?, target);
    send(&bridge, &sink, "check", "seed", "Check one more thing").await?;
    let entries = audit(root, target);
    assert_eq!(
        entries
            .iter()
            .filter(|call| call["method"] == "session/new")
            .count(),
        1
    );
    assert!(!entries.iter().any(|call| matches!(
        call["method"].as_str(),
        Some("session/load" | "session/resume")
    )));
    let prompts = entries
        .iter()
        .filter(|call| call["method"] == "session/prompt")
        .collect::<Vec<_>>();
    assert_eq!(prompts.len(), 2);
    let first = prompts[0]["params"]["prompt"][0]["text"].as_str().unwrap();
    assert!(
        first.contains("juniper-vault-83")
            && first.contains("hello")
            && first.ends_with("Continue from there")
    );
    assert!(!first.contains("unrelated-branch-49") && !first.contains("private thought"));
    assert_eq!(
        prompts[1]["params"]["prompt"][0]["text"],
        "Check one more thing"
    );
    assert_eq!(
        prompts[0]["params"]["sessionId"],
        prompts[1]["params"]["sessionId"]
    );
    bridge.shutdown().await
}

#[tokio::test]
async fn every_distinct_configured_backend_pair_transfers_completed_context() {
    let mut failures = Vec::new();
    for source in BACKENDS {
        for target in BACKENDS.into_iter().filter(|target| *target != source) {
            if let Err(error) = transfer(source, target).await {
                failures.push(format!("{source} -> {target}: {error}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} backend pairs failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
