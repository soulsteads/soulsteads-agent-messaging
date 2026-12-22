#![cfg(feature = "agent-network")]

use soulsteads_messaging::{config, runtime::{Bridge, Event, Sink}};
use std::sync::Arc;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
    process::Command,
    time::{sleep, timeout},
};

struct FixtureSink;
#[async_trait::async_trait]
impl Sink for FixtureSink {
    async fn emit(&self, _: Value) -> anyhow::Result<()> { Ok(()) }
}
fn message(bridge: &Arc<Bridge>, owner: &'static str, text: &'static str) -> tokio::task::JoinHandle<anyhow::Result<()>> {
    let bridge = bridge.clone();
    tokio::spawn(async move { bridge.handle(Event::web(owner, text), &FixtureSink).await })
}
async fn done(task: tokio::task::JoinHandle<anyhow::Result<()>>) {
    timeout(Duration::from_secs(10), task).await.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn ask_agent_keeps_sender_scope_but_not_recipient_or_completed_scope() {
    let root = tempfile::tempdir().unwrap();
    let audit = root.path().join("rpc.jsonl");
    let script = root.path().join("script.json");
    let counter = root.path().join("counter");
    let held_started = root.path().join("held-started");
    let held_release = root.path().join("held-release");
    std::fs::write(
        &script,
        json!([
            {"text":"reviewer warm","stopReason":"end_turn"},
            {"text":"builder held","startedFile":held_started,"releaseFile":held_release,"stopReason":"end_turn"},
            {"text":"recipient reply","stopReason":"end_turn"}
        ]).to_string(),
    ).unwrap();
    let settings = json!({
        "rateLimitSeconds": 0,
        "sessionStorePath": root.path().join("store.json"),
        "acp": {"defaultBackend":"codex", "backends":{"codex":{
            "command": env!("CARGO_BIN_EXE_acp-fixture"), "args":[],
            "env":{"ACP_FIXTURE_RPC_AUDIT":audit,"ACP_FIXTURE_MATRIX_SCRIPT":script,
                   "ACP_FIXTURE_MATRIX_COUNTER":counter}
        }}},
        "agentMessaging":{"enabled":true,"tools":{"enabled":true,"harness":"codex"},"agents":[
            {"id":"builder","name":"Builder","target":{"platform":"web","context":"builder","backend":"codex"},"allowedSenders":["reviewer"]},
            {"id":"reviewer","name":"Reviewer","target":{"platform":"web","context":"reviewer","backend":"codex"},"allowedSenders":["builder"]}
        ]},
        "web":{"enabled":true},
        "matrix":{"enabled":false},"telegram":{"enabled":false},"mattermost":{"enabled":false},
        "discord":{"enabled":false},"slack":{"enabled":false},"whatsapp":{"enabled":false}
    });
    let cfg = config::load(&settings.to_string(), &Default::default()).unwrap();
    let bridge = Arc::new(Bridge::new(cfg, Default::default(), root.path().join("sessions")).unwrap());
    bridge.prepare_agent_tools().await.unwrap();
    let client = reqwest::Client::new();
    done(message(&bridge, "reviewer", "warm reviewer")).await;
    let builder = message(&bridge, "builder", "hold builder");
    timeout(Duration::from_secs(10), async {
        while !held_started.exists() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let requests: Vec<Value> = std::fs::read_to_string(&audit)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let opened: Vec<_> = requests
        .iter()
        .filter(|r| r["method"] == "session/new")
        .collect();
    let reviewer_registration = opened[0]["params"]["mcpServers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "soulsteads_agents")
        .unwrap()
        .clone();
    let builder_registration = opened[1]["params"]["mcpServers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "soulsteads_agents")
        .unwrap()
        .clone();
    let post_tool = |registration: Value, id: u64, name: &'static str, arguments: Value| {
        let client = client.clone();
        async move {
            client.post(registration["url"].as_str().unwrap())
                .header("Authorization", registration["headers"][0]["value"].as_str().unwrap())
                .json(&json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
                .send().await.unwrap().json::<Value>().await.unwrap()
        }
    };
    let denied = post_tool(reviewer_registration, 1, "list_agents", json!({})).await;
    assert_eq!(
        denied["error"]["code"], -32003,
        "inactive recipient endpoint must be denied"
    );
    let ask = post_tool(
        builder_registration.clone(),
        2,
        "ask_agent",
        json!({"recipient":"reviewer","text":"return the scripted reply"}),
    )
    .await;
    assert!(
        ask["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("recipient reply"),
        "sender scope must survive the recipient turn: {ask}"
    );
    std::fs::write(&held_release, "release").unwrap();
    done(builder).await;
    let inactive = post_tool(builder_registration, 3, "list_agents", json!({})).await;
    assert_eq!(
        inactive["error"]["code"], -32003,
        "completed human root must revoke its endpoint scope"
    );
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn compiled_bridge_registers_tools_only_for_the_configured_codex_owner() {
    let root = tempfile::tempdir().unwrap();
    let audit = root.path().join("rpc.jsonl");
    let settings = json!({
        "rateLimitSeconds": 0,
        "sessionStorePath": root.path().join("store.json"),
        "acp": {"defaultBackend":"codex", "backends":{"codex":{
            "command": env!("CARGO_BIN_EXE_acp-fixture"), "args":[],
            "env":{"ACP_FIXTURE_RPC_AUDIT":audit}
        }}},
        "agentMessaging":{"enabled":true,"tools":{"enabled":true,"harness":"codex"},"agents":[
            {"id":"builder","name":"Builder","target":{"platform":"web","context":"builder","backend":"codex"},"allowedSenders":[]}
        ]},
        "web":{"enabled":true},
        "matrix":{"enabled":false},"telegram":{"enabled":false},"mattermost":{"enabled":false},
        "discord":{"enabled":false},"slack":{"enabled":false},"whatsapp":{"enabled":false}
    });
    let cfg = config::load(&settings.to_string(), &Default::default()).unwrap();
    let bridge = Arc::new(Bridge::new(cfg, Default::default(), root.path().join("sessions")).unwrap());
    bridge.prepare_agent_tools().await.unwrap();
    for owner in ["builder", "unregistered"] {
        done(message(&bridge, owner, "hello")).await;
    }
    let requests: Vec<Value> = std::fs::read_to_string(&audit)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    bridge.shutdown().await.unwrap();
    let opened: Vec<_> = requests
        .iter()
        .filter(|r| r["method"] == "session/new")
        .collect();
    assert_eq!(opened.len(), 2);
    assert_eq!(
        opened[0]["params"]["mcpServers"][0]["name"], "soulsteads_agents",
        "configured owner must receive its staged tool registration"
    );
    assert_eq!(
        opened[1]["params"]["mcpServers"],
        json!([]),
        "an unregistered conversation must not receive tools"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn codex_queued_review_answers_after_restart() {
    queued_review_answers_after_restart("codex").await;
}

#[cfg(unix)]
#[tokio::test]
async fn opencode_queued_review_answers_after_restart() {
    queued_review_answers_after_restart("opencode").await;
}

#[cfg(unix)]
async fn queued_review_answers_after_restart(harness: &str) {
    use std::os::unix::fs::PermissionsExt;

    const REVISION: &str = "1234567890abcdef1234567890abcdef12345678";
    let root = tempfile::tempdir().unwrap();
    let path = root.path();
    let queue = path.join("review-queue");
    std::fs::create_dir(&queue).unwrap();
    std::fs::set_permissions(&queue, std::fs::Permissions::from_mode(0o700)).unwrap();
    let audit = path.join("rpc.jsonl");
    let config = path.join("config.json");
    let script = path.join("script.json");
    let (reviewer_started, builder_started) =
        (path.join("reviewer-first"), path.join("builder-first"));
    let first_release = path.join("release-first");
    let (review_started, review_release) =
        (path.join("review-started"), path.join("review-release"));
    let (sender_started, sender_release) = (
        path.join("builder-reconnected"),
        path.join("release-sender"),
    );
    std::fs::write(&script, json!([
        {"text":"human reviewer turn","startedFile":reviewer_started,"releaseFile":first_release,"stopReason":"end_turn"},
        {"text":"human builder turn","startedFile":builder_started,"releaseFile":first_release,"stopReason":"end_turn"},
        {"text":"reviewer reattached","stopReason":"end_turn"},
        {"text":"Synthetic review verdict","startedFile":review_started,"releaseFile":review_release,"stopReason":"end_turn"},
        {"text":"builder checks review","startedFile":sender_started,"releaseFile":sender_release,"stopReason":"end_turn"}
    ]).to_string()).unwrap();
    let settings = json!({
        "rateLimitSeconds":0, "sessionStorePath":path.join("store.json"),
        "acp":{"defaultBackend":harness,"backends":{(harness):{
            "command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],
            "env":{"ACP_FIXTURE_RPC_AUDIT":audit,"ACP_FIXTURE_MATRIX_SCRIPT":script,
                   "ACP_FIXTURE_MATRIX_COUNTER":path.join("counter")}
        }}},
        "agentMessaging":{"enabled":true,"tools":{"enabled":true,"harness":harness,
            "reviewQueueDir":queue},"agents":[
            {"id":"builder","name":"Builder","target":{"platform":"web","context":"builder","backend":harness},"allowedSenders":[]},
            {"id":"reviewer","name":"Reviewer","target":{"platform":"web","context":"reviewer","backend":harness},
                "allowedSenders":["builder"],"acceptQueuedReviews":true}
        ]},
        "web":{"enabled":true},
        "matrix":{"enabled":false},"telegram":{"enabled":false},"mattermost":{"enabled":false},
        "discord":{"enabled":false},"slack":{"enabled":false},"whatsapp":{"enabled":false}
    });
    std::fs::write(&config, settings.to_string()).unwrap();
    std::fs::create_dir(path.join("home")).unwrap();
    let http = reqwest::Client::new();
    let start = |boot: &'static str| async move {
        let control = path.join(boot);
        std::fs::create_dir(&control).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .current_dir(path)
            .args(["--ignored", "--exact", "review_queue_bridge_fixture"])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", path.join("home"))
            .env("REVIEW_QUEUE_FIXTURE_CONTROL", &control)
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        timeout(Duration::from_secs(10), async {
            while !control.join("ready").exists() {
                assert!(child.try_wait().unwrap().is_none(), "fixture exited before ready");
                sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .unwrap();
        (child, control)
    };
    let send_turn = |control: &std::path::Path, owner: &str, text: &str| {
        // Publish the complete fixture prompt atomically.
        let tmp = control.join(format!("{owner}.tmp"));
        std::fs::write(&tmp, text).unwrap();
        std::fs::rename(tmp, control.join(format!("{owner}.prompt"))).unwrap();
    };
    let registration = |owner: &str| {
        std::fs::read_to_string(&audit)
            .unwrap()
            .lines()
            .rev()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find_map(|entry| {
                let cwd = entry["params"]["cwd"].as_str()?;
                if !cwd.ends_with(&format!("/{owner}")) {
                    return None;
                }
                entry["params"]["mcpServers"]
                    .as_array()?
                    .iter()
                    .find(|server| server["name"] == "soulsteads_agents")
                    .cloned()
            })
            .unwrap()
    };
    let call = |registration: Value, tool: &'static str, arguments: Value| {
        let http = http.clone();
        async move {
            http.post(registration["url"].as_str().unwrap())
                .header("Authorization", registration["headers"][0]["value"].as_str().unwrap())
                .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":arguments}}))
                .send().await.unwrap().json::<Value>().await.unwrap()
        }
    };

    let (mut child, control) = start("first-boot").await;
    send_turn(&control, "reviewer", "hold reviewer");
    await_marker(&reviewer_started).await;
    send_turn(&control, "builder", "hold builder");
    await_marker(&builder_started).await;
    let sender = registration("builder");
    let agents = call(sender.clone(), "list_agents", json!({})).await;
    assert_eq!(
        agents["result"]["structuredContent"]["agents"][0]["acceptsQueuedReviews"],
        true
    );
    let request = json!({"recipient":"reviewer","revision":REVISION,
        "idempotencyKey":"review-change-1","text":"Check the synthetic revision"});
    let accepted = call(sender.clone(), "send_agent", request.clone()).await;
    assert_eq!(
        accepted["result"]["structuredContent"]["status"], "queued",
        "{accepted}"
    );
    let id = accepted["result"]["structuredContent"]["requestId"].clone();
    assert!(id.is_string());
    let duplicate = call(sender.clone(), "send_agent", request.clone()).await;
    assert_eq!(duplicate["result"]["structuredContent"]["requestId"], id);
    let mut changed = request.clone();
    changed["text"] = json!("different review");
    assert_eq!(
        call(sender.clone(), "send_agent", changed).await["error"]["code"],
        -32602
    );
    let mut extra = request;
    extra["idempotencyKey"] = json!("another-review");
    assert_eq!(
        call(sender.clone(), "send_agent", extra).await["error"]["code"],
        -32001
    );
    let read = json!({"requestId":id});
    assert_eq!(
        call(
            registration("reviewer"),
            "agent_request_status",
            read.clone()
        )
        .await["error"]["code"],
        -32003
    );
    sleep(Duration::from_millis(1200)).await;
    let still_queued = call(sender, "agent_request_status", read.clone()).await;
    assert_eq!(
        still_queued["result"]["structuredContent"]["status"],
        "queued"
    );
    child.kill().await.unwrap();
    assert_sigkill(&mut child).await;
    std::fs::write(&first_release, "").unwrap();

    let (mut child, control) = start("second-boot").await;
    send_turn(&control, "reviewer", "reattach reviewer");
    await_marker(&control.join("reviewer.done")).await;
    await_marker(&review_started).await;
    send_turn(&control, "builder", "retrieve review");
    await_marker(&sender_started).await;
    let sender = registration("builder");
    let running = call(sender.clone(), "agent_request_status", read.clone()).await;
    assert_eq!(
        running["result"]["structuredContent"]["status"], "running",
        "{running}"
    );
    std::fs::write(&review_release, "").unwrap();
    timeout(Duration::from_secs(6), async {
        loop {
            let answer = call(sender.clone(), "agent_request_status", read.clone()).await;
            let data = &answer["result"]["structuredContent"];
            if data["status"] == "answered" {
                assert_eq!(data["reply"], "Synthetic review verdict");
                assert_eq!(data["revision"], REVISION);
                break;
            }
            assert_eq!(data["status"], "running", "{answer}");
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    std::fs::write(&sender_release, "").unwrap();
    await_marker(&control.join("builder.done")).await;
    let requests: Vec<Value> = std::fs::read_to_string(&audit)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let prompts: Vec<Value> = requests
        .iter()
        .filter(|entry| entry["method"] == "session/prompt")
        .flat_map(|entry| entry["params"]["prompt"].as_array().into_iter().flatten())
        .filter_map(|segment| serde_json::from_str(segment["text"].as_str()?).ok())
        .filter(|prompt: &Value| prompt["kind"] == "review")
        .collect();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["sender"], "builder");
    assert_eq!(prompts[0]["requestId"], id);
    assert_eq!(prompts[0]["revision"], REVISION);
    child.kill().await.unwrap();
    assert_sigkill(&mut child).await;
}

#[cfg(unix)]
async fn await_marker(path: &std::path::Path) {
    timeout(Duration::from_secs(10), async {
        while !path.exists() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("fixture marker missing at {}", path.display()));
}

#[cfg(unix)]
async fn assert_sigkill(child: &mut tokio::process::Child) {
    use std::os::unix::process::ExitStatusExt;
    assert_eq!(child.wait().await.unwrap().signal(), Some(9));
}

// The executable only exposes this fixture to the integration-test runner. The
// file inbox drives synthetic chat events; the scoped MCP listener remains real.
#[cfg(unix)]
#[tokio::test]
#[ignore = "subprocess fixture for the review queue crash/restart tests"]
async fn review_queue_bridge_fixture() {
    let Some(control) = std::env::var_os("REVIEW_QUEUE_FIXTURE_CONTROL") else {
        return;
    };
    let control = std::path::PathBuf::from(control);
    let root = std::env::current_dir().unwrap();
    let environment = std::env::vars().collect();
    let settings = std::fs::read_to_string(root.join("config.json")).unwrap();
    let cfg = config::load(&settings, &environment).unwrap();
    let bridge = Arc::new(Bridge::new(cfg, environment, root).unwrap());
    bridge.prepare_agent_tools().await.unwrap();

    let mut turns = tokio::task::JoinSet::new();
    let review_bridge = bridge.clone();
    turns.spawn(async move {
        let mut poll = tokio::time::interval(Duration::from_secs(1));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            poll.tick().await;
            review_bridge.poll_agent_reviews().await.unwrap();
        }
    });
    for owner in ["reviewer", "builder"] {
        let bridge = bridge.clone();
        let control = control.clone();
        turns.spawn(async move {
            let prompt = control.join(format!("{owner}.prompt"));
            await_marker(&prompt).await;
            let text = std::fs::read_to_string(prompt).unwrap();
            bridge.handle(Event::web(owner, &text), &FixtureSink).await.unwrap();
            std::fs::write(control.join(format!("{owner}.done")), "").unwrap();
        });
    }
    std::fs::write(control.join("ready"), "").unwrap();
    while let Some(turn) = turns.join_next().await {
        turn.unwrap();
    }
    unreachable!("review worker stopped before the fixture was killed");
}
