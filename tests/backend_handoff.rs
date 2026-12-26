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
async fn cancel_can_reach_the_queue_before_its_chat_acknowledgement_returns() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let bridge = setup(root, "pi", 0.0);
    let sink = Capture::default();
    let gate = StatusGate::default();
    send(&bridge, &sink, "seed", "", "!agent Remember this").await?;
    let baseline = std::fs::read(root.join("store.json"))?;
    let mut queue = std::pin::pin!(send(
        &bridge,
        &gate,
        "queue",
        "seed",
        "!agent /backend codex --carry"
    ));
    tokio::select! {
        _ = gate.entered.notified() => {},
        result = &mut queue => panic!("queue did not wait on its chat acknowledgement: {result:?}"),
    }
    let cancel = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        send(&bridge, &sink, "cancel", "seed", "!agent /cancel"),
    )
    .await;
    gate.release.notify_one();
    queue.await?;
    let cancelled = sink
        .0
        .lock()
        .await
        .iter()
        .any(|event| event["text"] == "Queued context handoff cancelled.");
    let unchanged = baseline == std::fs::read(root.join("store.json"))?;
    send(
        &bridge,
        &sink,
        "next",
        "seed",
        "!agent Continue on the source",
    )
    .await?;
    bridge.shutdown().await?;
    assert!(
        cancel.is_ok() && cancelled,
        "cancel missed the already announced queue"
    );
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
    setup_with(root, source, rate, |_| {})
}

fn setup_with(
    root: &Path,
    source: &str,
    rate: f64,
    configure: impl FnOnce(&mut BTreeMap<&str, Value>),
) -> Bridge {
    setup_mode(
        root,
        source,
        rate,
        json!({"backendContextHandoff": true}),
        configure,
    )
}

fn setup_mode(
    root: &Path,
    source: &str,
    rate: f64,
    additional: Value,
    configure: impl FnOnce(&mut BTreeMap<&str, Value>),
) -> Bridge {
    let mut backends = BACKENDS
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
    configure(&mut backends);
    let mut supplied = json!({
        "trigger": "!agent", "rateLimitSeconds": rate, "sessionStorePath": root.join("store.json"),
        "mattermost": {"allowedChannels": ["channel"], "allowedUsers": ["owner"],
            "threadIsolation": true, "respondToThreadReplies": true},
        "acp": {"defaultBackend": source, "backends": backends}
    });
    supplied["mattermost"]
        .as_object_mut()
        .unwrap()
        .extend(additional.as_object().unwrap().clone());
    let config = config::load(&supplied.to_string(), &BTreeMap::new()).unwrap();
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

#[tokio::test]
async fn cancel_held_target_startup_releases_source_without_target_release() -> anyhow::Result<()> {
    cancel_held_startup("INIT").await
}

#[tokio::test]
async fn cancel_held_target_session_creation_releases_source_without_target_release()
-> anyhow::Result<()> {
    cancel_held_startup("NEW").await
}

async fn cancel_held_startup(stage: &str) -> anyhow::Result<()> {
    use std::time::Duration;

    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let started = root.join("started");
    let release = root.join("release");
    let bridge = setup_with(root, "pi", 0.0, |backends| {
        let env = backends.get_mut("codex").unwrap()["env"]
            .as_object_mut()
            .unwrap();
        env.insert(format!("ACP_FIXTURE_{stage}_STARTED_FILE"), json!(started));
        env.insert(format!("ACP_FIXTURE_{stage}_RELEASE_FILE"), json!(release));
    });
    let sink = Capture::default();
    send(&bridge, &sink, "seed", "", "!agent Remember this").await?;
    send(
        &bridge,
        &sink,
        "queue",
        "seed",
        "!agent /backend codex --carry",
    )
    .await?;
    let before = std::fs::read(root.join("store.json"))?;
    let mut target = std::pin::pin!(send(&bridge, &sink, "next", "seed", "!agent Continue"));
    tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                _ = async { while !started.exists() { tokio::time::sleep(Duration::from_millis(5)).await; } } => {},
                result = &mut target => panic!("target did not wait in {stage}: {result:?}"),
            }
        }).await?;
    send(&bridge, &sink, "cancel", "seed", "!agent /cancel").await?;
    // Keep release absent until completion, so the test cannot pass merely
    // by permitting the old blocked initialize/session-new operation.
    let stopped = tokio::time::timeout(Duration::from_secs(2), &mut target).await;
    if stopped.is_err() {
        // Let the red fixture unwind safely rather than leaking a process.
        std::fs::write(&release, "")?;
        target.await?;
        panic!("handoff remained blocked during {stage}");
    }
    stopped??;
    assert!(!release.exists());
    assert_eq!(std::fs::read(root.join("store.json"))?, before);
    send(
        &bridge,
        &sink,
        "source",
        "seed",
        "!agent Source still works",
    )
    .await?;
    assert_eq!(bridge.selected("mattermost", "channel:seed")?, "pi");
    assert_eq!(
        audit(root, "pi")
            .iter()
            .filter(|row| row["method"] == "session/prompt")
            .count(),
        2
    );
    assert!(
        !audit(root, "codex")
            .iter()
            .any(|row| row["method"] == "session/prompt")
    );
    assert!(
        sink.0
            .lock()
            .await
            .iter()
            .any(|event| event["text"] == "Context handoff cancelled before dispatch.")
    );
    bridge.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn saved_target_binding_survives_round_trip() -> anyhow::Result<()> {
    saved_binding_and_reload(false).await
}

#[tokio::test]
async fn queued_reload_clears_context_and_queue_together() -> anyhow::Result<()> {
    saved_binding_and_reload(true).await
}

async fn saved_binding_and_reload(reload: bool) -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let bridge = setup_with(root, "pi", 0.0, |backends| {
        for name in ["pi", "codex"] {
            backends.get_mut(name).unwrap()["args"] = json!(["--echo-prompt"]);
        }
    });
    let sink = Capture::default();
    send(&bridge, &sink, "seed", "", "!agent Original source").await?;
    let first_id = audit(root, "pi")
        .into_iter()
        .find(|row| row["method"] == "session/prompt")
        .unwrap()["params"]["sessionId"]
        .clone();
    if reload {
        send(
            &bridge,
            &sink,
            "queued",
            "seed",
            "!agent /backend codex --carry",
        )
        .await?;
        send(&bridge, &sink, "reload", "seed", "!agent /reload").await?;
        send(&bridge, &sink, "status", "seed", "!agent /backend status").await?;
        send(
            &bridge,
            &sink,
            "afterreload",
            "seed",
            "!agent Source after reload",
        )
        .await?;
        assert!(audit(root, "codex").is_empty());
        assert_eq!(bridge.selected("mattermost", "channel:seed")?, "pi");
        assert!(sink.0.lock().await.iter().any(|event| {
            event["text"]
                .as_str()
                .is_some_and(|s| s.contains("Queued context handoff cleared"))
        }));
    }
    send(
        &bridge,
        &sink,
        "queue",
        "seed",
        "!agent /backend codex --carry",
    )
    .await?;
    send(&bridge, &sink, "switch", "seed", "!agent Start target").await?;
    assert_eq!(bridge.selected("mattermost", "channel:seed")?, "codex");
    let target_id = audit(root, "codex")
        .into_iter()
        .find(|row| row["method"] == "session/prompt")
        .unwrap()["params"]["sessionId"]
        .clone();
    assert_ne!(first_id, target_id);
    let before = std::fs::read(root.join("store.json"))?;
    send(
        &bridge,
        &sink,
        "reverse",
        "seed",
        "!agent /backend pi --carry",
    )
    .await?;
    assert_eq!(std::fs::read(root.join("store.json"))?, before);
    send(
        &bridge,
        &sink,
        "reverse-next",
        "seed",
        "!agent Still on target",
    )
    .await?;
    assert_eq!(bridge.selected("mattermost", "channel:seed")?, "codex");
    assert_eq!(
        soulsteads_messaging::store::Store::new(root.join("store.json"))
            .get("mattermost", "channel:seed", "pi")?
            .unwrap()
            .session_id,
        first_id.as_str().unwrap()
    );
    assert!(sink.0.lock().await.iter().any(|event| {
        event["text"]
            .as_str()
            .is_some_and(|s| s.contains("target already has a saved session"))
    }));
    send(&bridge, &sink, "ordinary", "seed", "!agent /backend pi").await?;
    send(
        &bridge,
        &sink,
        "resume",
        "seed",
        "!agent Continue original source",
    )
    .await?;
    let last = audit(root, "pi")
        .into_iter()
        .filter(|row| row["method"] == "session/prompt")
        .last()
        .unwrap();
    assert_eq!(last["params"]["sessionId"], first_id);
    assert_eq!(
        last["params"]["prompt"][0]["text"],
        "Continue original source"
    );
    bridge.shutdown().await
}

#[tokio::test]
async fn delayed_queue_ack_refusal_does_not_charge_immediate_retry() -> anyhow::Result<()> {
    use std::time::Duration;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let bridge = setup(root, "pi", 0.25);
    let sink = Capture::default();
    let gate = StatusGate::default();
    send(&bridge, &sink, "seed", "", "!agent First text").await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut queued = std::pin::pin!(send(
        &bridge,
        &gate,
        "queue",
        "seed",
        "!agent /backend codex --carry"
    ));
    tokio::select! {
        _ = gate.entered.notified() => {},
        result = &mut queued => panic!("queue did not wait for acknowledgement: {result:?}"),
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    send(
        &bridge,
        &sink,
        "refused",
        "seed",
        "!agent First followup refused",
    )
    .await?;
    assert!(sink.0.lock().await.iter().any(|row| {
        row["text"]
            .as_str()
            .is_some_and(|s| s.contains("Your message did not run; please retry"))
    }));
    assert!(audit(root, "codex").is_empty());
    gate.release.notify_one();
    queued.await?;
    send(&bridge, &sink, "retry", "seed", "!agent Immediate retry").await?;
    assert_eq!(bridge.selected("mattermost", "channel:seed")?, "codex");
    let prompts = audit(root, "codex")
        .into_iter()
        .filter(|row| row["method"] == "session/prompt")
        .collect::<Vec<_>>();
    assert_eq!(prompts.len(), 1);
    let text = prompts[0]["params"]["prompt"][0]["text"].as_str().unwrap();
    assert!(text.ends_with("Immediate retry"));
    assert!(!text.contains("First followup refused"));
    bridge.shutdown().await
}

#[derive(Default)]
struct MediaCapture {
    events: Capture,
    uploads: Mutex<Vec<(String, Vec<u8>)>>,
}
#[async_trait]
impl Sink for MediaCapture {
    async fn emit(&self, event: Value) -> anyhow::Result<()> {
        self.events.emit(event).await
    }
    async fn upload(&self, name: &str, _mime: &str, bytes: Vec<u8>) -> anyhow::Result<()> {
        self.uploads.lock().await.push((name.into(), bytes));
        Ok(())
    }
}

#[tokio::test]
async fn first_target_reply_delivers_answer_and_tool_media_once() -> anyhow::Result<()> {
    use soulsteads_messaging::store::Store;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let script = root.join("target-script.json");
    let bridge = setup_with(root, "pi", 0.0, |backends| {
        let env = backends.get_mut("codex").unwrap()["env"]
            .as_object_mut()
            .unwrap();
        env.insert("ACP_FIXTURE_MATRIX_SCRIPT".into(), json!(script));
        env.insert(
            "ACP_FIXTURE_MATRIX_COUNTER".into(),
            json!(root.join("target-counter")),
        );
    });
    let sink = MediaCapture::default();
    send(&bridge, &sink, "seed", "", "!agent Seed text only").await?;
    let entry = Store::new(root.join("store.json"))
        .get("mattermost", "channel:seed", "pi")?
        .unwrap();
    let cwd = std::path::PathBuf::from(entry.cwd);
    std::fs::write(cwd.join("answer.txt"), "answer file")?;
    std::fs::write(cwd.join("tool.txt"), "tool file")?;
    std::fs::write(&script, json!([{
        "updates":[{"update":{"sessionUpdate":"tool_call_update","toolCallId":"fixture-file","status":"completed","rawOutput":{"output":"[DOCLIBRARY_DOC]tool.txt[/DOCLIBRARY_DOC]"}}}],
        "text":"Here are the files. [DOCLIBRARY_DOC]answer.txt[/DOCLIBRARY_DOC] [DOCLIBRARY_DOC]answer.txt[/DOCLIBRARY_DOC]",
        "stopReason":"end_turn"
    }]).to_string())?;
    send(
        &bridge,
        &sink,
        "queue",
        "seed",
        "!agent /backend codex --carry",
    )
    .await?;
    send(&bridge, &sink, "next", "seed", "!agent Continue").await?;
    assert_eq!(bridge.selected("mattermost", "channel:seed")?, "codex");
    let uploads = sink.uploads.lock().await;
    assert_eq!(uploads.len(), 2);
    assert!(uploads.contains(&("answer.txt".into(), b"answer file".to_vec())));
    assert!(uploads.contains(&("tool.txt".into(), b"tool file".to_vec())));
    drop(uploads);
    assert!(
        sink.events
            .0
            .lock()
            .await
            .iter()
            .any(|row| row["text"] == "Here are the files.")
    );
    // Carry into a fresh third backend: media markers/results do not become excerpts.
    send(
        &bridge,
        &sink,
        "queue2",
        "seed",
        "!agent /backend claude --carry",
    )
    .await?;
    send(&bridge, &sink, "third", "seed", "!agent Continue again").await?;
    let target = audit(root, "claude")
        .into_iter()
        .find(|row| row["method"] == "session/prompt")
        .unwrap();
    let text = target["params"]["prompt"][0]["text"].as_str().unwrap();
    assert!(text.contains("Here are the files."));
    assert!(
        !text.contains("DOCLIBRARY") && !text.contains("answer.txt") && !text.contains("tool.txt")
    );
    bridge.shutdown().await
}

#[tokio::test]
async fn default_handoff_requires_explicit_carry_and_existing_private_scope() -> anyhow::Result<()>
{
    for (override_config, allowed) in [
        (json!({}), true),
        (json!({"backendContextHandoff":false}), false),
        (json!({"backendContextHandoff":"yes"}), false),
        (json!({"allowedUsers":["owner","another"]}), false),
        (json!({"threadIsolation":false}), false),
    ] {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let bridge = setup_mode(root, "pi", 0.0, override_config, |_| {});
        let sink = Capture::default();
        // One ordinary switch and a prompt never transfer preceding text.
        send(&bridge, &sink, "seed", "", "!agent Ordinary source marker").await?;
        send(&bridge, &sink, "ordinary", "seed", "!agent /backend codex").await?;
        send(
            &bridge,
            &sink,
            "ordinary-next",
            "seed",
            "!agent Ordinary target message",
        )
        .await?;
        let ordinary = audit(root, "codex")
            .into_iter()
            .find(|row| row["method"] == "session/prompt")
            .unwrap();
        assert_eq!(
            ordinary["params"]["prompt"][0]["text"],
            "Ordinary target message"
        );
        // Only this explicit request can arm a fresh target on the same scope.
        send(
            &bridge,
            &sink,
            "carry",
            "seed",
            "!agent /backend claude --carry",
        )
        .await?;
        assert!(audit(root, "claude").is_empty());
        send(
            &bridge,
            &sink,
            "carry-next",
            "seed",
            "!agent Explicit carry followup",
        )
        .await?;
        if allowed {
            let target = audit(root, "claude")
                .into_iter()
                .find(|row| row["method"] == "session/prompt")
                .unwrap();
            let prompt = target["params"]["prompt"][0]["text"].as_str().unwrap();
            assert!(
                prompt.contains("Ordinary target message")
                    && prompt.ends_with("Explicit carry followup")
            );
            assert!(!prompt.contains("Ordinary source marker"));
            assert_eq!(bridge.selected("mattermost", "channel:seed")?, "claude");
        } else {
            assert!(audit(root, "claude").is_empty());
            assert!(sink.0.lock().await.iter().any(|row| {
                row["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("Context handoff must be enabled"))
            }));
        }
        bridge.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn ordinary_mattermost_overlap_keeps_existing_admission_with_default_handoff()
-> anyhow::Result<()> {
    use std::time::Duration;
    let mut pending = Vec::new();
    for config_override in [json!({"backendContextHandoff":false}), json!({})] {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let started = root.join("started");
        let release = root.join("release");
        let enabled = config_override.get("backendContextHandoff").is_none();
        let bridge = setup_mode(root, "pi", 0.0, config_override, |backends| {
            let env = backends.get_mut("pi").unwrap()["env"]
                .as_object_mut()
                .unwrap();
            env.insert("ACP_FIXTURE_INIT_STARTED_FILE".into(), json!(started));
            env.insert("ACP_FIXTURE_INIT_RELEASE_FILE".into(), json!(release));
        });
        let sink = Capture::default();
        let mut first = Box::pin(send(
            &bridge,
            &sink,
            "seed",
            "",
            "!agent First ordinary input",
        ));
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                _ = async { while !started.exists(){tokio::time::sleep(Duration::from_millis(5)).await;} } => {},
                result = &mut first => panic!("ordinary initialization did not hold: {result:?}"),
            }
        }).await?;
        if enabled {
            // An explicit writer cannot acquire the handoff while the normal
            // request is admitted. It must be visibly refused, not armed.
            tokio::time::timeout(
                Duration::from_secs(1),
                send(
                    &bridge,
                    &sink,
                    "racing-carry",
                    "seed",
                    "!agent /backend codex --carry",
                ),
            )
            .await??;
            let events = sink.0.lock().await;
            assert!(events.iter().any(|row| {
                row["text"]
                    .as_str()
                    .is_some_and(|s| s.contains("Your message did not run; please retry"))
            }));
            assert!(!events.iter().any(|row| {
                row["text"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("Context handoff to codex queued"))
            }));
        }
        let mut second = Box::pin(send(
            &bridge,
            &sink,
            "second",
            "seed",
            "!agent Second ordinary input",
        ));
        let result = tokio::time::timeout(Duration::from_millis(100), &mut second).await;
        pending.push(result.is_err());
        std::fs::write(&release, "")?;
        if let Ok(settled) = result {
            settled?;
            first.await?;
        } else {
            let (a, b) = tokio::join!(first, second);
            a?;
            b?;
        }
        assert!(
            audit(root, "codex").is_empty(),
            "refused queue request must not arm the next message"
        );
        bridge.shutdown().await?;
    }
    assert_eq!(
        pending,
        vec![true, true],
        "default availability changed ordinary no-handoff admission while initialization held"
    );
    Ok(())
}
