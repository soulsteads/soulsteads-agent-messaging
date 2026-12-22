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
    use axum::{
        Json, Router,
        extract::ws::WebSocketUpgrade,
        routing::{get, post},
    };
    use std::{future::IntoFuture, os::unix::fs::DirBuilderExt, process::Stdio};
    use tokio::sync::mpsc;

    const TOKEN: &str = "fixture-mattermost-token";
    const HUMAN: &str = "fixture-human";
    // Gateway manifests reject legacy agentMessaging settings. Use the real
    // service's supported Mattermost connector against a loopback-only peer.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (ready, mut connections) = mpsc::channel(2);
    let (outbound, mut replies) = mpsc::channel(16);
    let router = Router::new()
        .route("/api/v4/users/me", get(|| async {
            Json(json!({"id":"fixture-bot","username":"bridge"}))
        }))
        .route("/api/v4/posts", post(move |Json(post): Json<Value>| {
            let outbound = outbound.clone();
            async move {
                outbound.send(post.clone()).await.unwrap();
                Json(json!({"id":"fixture-reply","channel_id":post["channel_id"],"message":post["message"]}))
            }
        }))
        .route("/api/v4/websocket", get(move |upgrade: WebSocketUpgrade| {
            let ready = ready.clone();
            async move {
                upgrade.on_upgrade(move |mut socket| async move {
                    let challenge = socket.recv().await.unwrap().unwrap();
                    let auth: Value = serde_json::from_str(challenge.to_text().unwrap()).unwrap();
                    assert_eq!(auth["action"], "authentication_challenge");
                    assert_eq!(auth["data"]["token"], TOKEN);
                    let (input, mut events) = mpsc::channel(1);
                    ready.send(input).await.unwrap();
                    loop {
                        tokio::select! {
                            frame = socket.recv() => match frame {
                                None | Some(Err(_)) | Some(Ok(axum::extract::ws::Message::Close(_))) => break,
                                _ => {}
                            },
                            event = events.recv() => {
                                let Some(event): Option<String> = event else { break };
                                socket.send(axum::extract::ws::Message::Text(event.into())).await.unwrap();
                            }
                        }
                    }
                })
            }
        }));
    let mut server = tokio::task::JoinSet::new();
    server.spawn(axum::serve(listener, router).into_future());

    const REVISION: &str = "1234567890abcdef1234567890abcdef12345678";
    let mut root = tempfile::tempdir().unwrap();
    let path = &root.path().canonicalize().unwrap();
    let queue = path.join("review-queue");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&queue)
        .unwrap();
    let audit = path.join("rpc.jsonl");
    let prompt_audit = path.join("prompts.jsonl");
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
    let _release_on_drop = ReleaseMarkers {
        root: &mut root,
        paths: [&first_release, &review_release, &sender_release],
    };
    std::fs::write(&script, json!([
        {"text":"human reviewer turn","startedFile":reviewer_started,"releaseFile":first_release,"stopReason":"end_turn"},
        {"text":"human builder turn","startedFile":builder_started,"releaseFile":first_release,"stopReason":"end_turn"},
        {"text":"reviewer reattached","stopReason":"end_turn"},
        {"text":"Synthetic review verdict","startedFile":review_started,"releaseFile":review_release,"stopReason":"end_turn"},
        {"text":"builder checks review","startedFile":sender_started,"releaseFile":sender_release,"stopReason":"end_turn"}
    ]).to_string()).unwrap();
    let settings = json!({
        "rateLimitSeconds":0, "sessionStorePath":path.join("store.json"),
        "toolMessages":{"mode":"off"},
        "acp":{"defaultBackend":harness,"backends":{(harness):{
            "command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],
            "env":{"ACP_FIXTURE_RPC_AUDIT":audit,"ACP_FIXTURE_MATRIX_SCRIPT":script,
                   "ACP_FIXTURE_MATRIX_COUNTER":path.join("counter"),"ACP_FIXTURE_MATRIX_AUDIT":prompt_audit}
        }}},
        "agentMessaging":{"enabled":true,"tools":{"enabled":true,"harness":harness,
            "reviewQueueDir":queue},"agents":[
            {"id":"builder","name":"Builder","target":{"platform":"mattermost","context":"builder","backend":harness},"allowedSenders":[]},
            {"id":"reviewer","name":"Reviewer","target":{"platform":"mattermost","context":"reviewer","backend":harness},
                "allowedSenders":["builder"],"acceptQueuedReviews":true}
        ]},
        "web":{"enabled":false},
        "mattermost":{"enabled":true,"url":origin,"token":TOKEN,"threadIsolation":false,
                      "allowedChannels":["builder","reviewer"],"allowedUsers":[HUMAN]},
        "matrix":{"enabled":false},"telegram":{"enabled":false},
        "discord":{"enabled":false},"slack":{"enabled":false},"whatsapp":{"enabled":false}
    });
    std::fs::write(&config, settings.to_string()).unwrap();
    std::fs::create_dir(path.join("home")).unwrap();
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let start = |boot: &str| {
        let log = path.join(boot);
        let child = Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
            .current_dir(path)
            .args(["--serve", "--config"])
            .arg(&config)
            .env_clear()
            .env("HOME", path.join("home"))
            .env("SESSION_BASE_DIR", path.join("sessions"))
            .env("TMPDIR", path)
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        (child, log)
    };
    let send_turn = |input: &mpsc::Sender<String>, owner: &str, id: &str, text: &str| {
        let input = input.clone();
        let post =
            json!({"id":id,"channel_id":owner,"user_id":HUMAN,"message":format!("!oc {text}")});
        async move {
            input
                .send(
                    json!({"event":"posted","data":{"post":post.to_string(),"channel_type":"O"}})
                        .to_string(),
                )
                .await
                .unwrap();
        }
    };
    let review_prompts = || {
        std::fs::read_to_string(&prompt_audit)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter(|entry| entry["method"] == "session/prompt")
            .filter_map(|entry| serde_json::from_str::<Value>(entry["text"].as_str()?).ok())
            .filter(|prompt| prompt["kind"] == "review")
            .collect::<Vec<_>>()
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
            let url = reqwest::Url::parse(registration["url"].as_str().unwrap()).unwrap();
            assert_eq!(url.scheme(), "http");
            assert_eq!(url.host_str(), Some("127.0.0.1"));
            http.post(url)
                .header("Authorization", registration["headers"][0]["value"].as_str().unwrap())
                .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":arguments}}))
                .send().await.unwrap().json::<Value>().await.unwrap()
        }
    };

    let (mut child, log) = start("first-boot.log");
    let input = connector_ready(&mut child, &log, &mut connections).await;
    send_turn(&input, "reviewer", "reviewer-first", "hold reviewer").await;
    await_marker(&reviewer_started).await;
    send_turn(&input, "builder", "builder-first", "hold builder").await;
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
    let mut extra = request.clone();
    extra["idempotencyKey"] = json!("another-review");
    assert_eq!(
        call(sender.clone(), "send_agent", extra).await["error"]["code"],
        -32001
    );
    let read = json!({"requestId":id});
    let reviewer = registration("reviewer");
    let visible = call(reviewer.clone(), "list_agents", json!({})).await;
    assert!(
        visible["result"]["structuredContent"]["agents"].is_array(),
        "{visible}"
    );
    assert_eq!(
        call(reviewer, "agent_request_status", read.clone()).await["error"]["code"],
        -32003
    );
    sleep(Duration::from_millis(1200)).await;
    let still_queued = call(sender, "agent_request_status", read.clone()).await;
    assert_eq!(
        still_queued["result"]["structuredContent"]["status"],
        "queued"
    );
    assert!(
        review_prompts().is_empty(),
        "the busy reviewer must not dispatch before restart"
    );
    child.kill().await.unwrap();
    assert_sigkill(&mut child).await;
    drop(input);
    std::fs::write(&first_release, "").unwrap();

    let (mut child, log) = start("second-boot.log");
    let input = connector_ready(&mut child, &log, &mut connections).await;
    send_turn(&input, "reviewer", "reviewer-second", "reattach reviewer").await;
    await_reply(&mut replies, "reviewer", "reviewer reattached").await;
    await_marker(&review_started).await;
    assert_eq!(review_prompts().len(), 1);
    send_turn(&input, "builder", "builder-second", "retrieve review").await;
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
    let replay = call(sender.clone(), "send_agent", request).await;
    assert_eq!(
        replay["result"]["structuredContent"]["requestId"], id,
        "{replay}"
    );
    assert_eq!(
        replay["result"]["structuredContent"]["status"], "answered",
        "{replay}"
    );
    sleep(Duration::from_millis(1200)).await;
    let retained = call(sender.clone(), "agent_request_status", read).await;
    assert_eq!(
        retained["result"]["structuredContent"]["status"], "answered",
        "{retained}"
    );
    std::fs::write(&sender_release, "").unwrap();
    await_reply(&mut replies, "builder", "builder checks review").await;
    timeout(Duration::from_secs(5), async {
        loop {
            // The connector POST can arrive before the handler exits its scope.
            if call(sender.clone(), "list_agents", json!({})).await["error"]["code"] == -32003 {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("completed builder turn must revoke its tool scope");
    let prompts = review_prompts();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["sender"], "builder");
    assert_eq!(prompts[0]["requestId"], id);
    assert_eq!(prompts[0]["revision"], REVISION);
    // SAFETY: this is the still-owned, unreaped second gateway child.
    assert_eq!(
        unsafe { libc::kill(child.id().unwrap() as i32, libc::SIGTERM) },
        0
    );
    let exit = timeout(Duration::from_secs(10), child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(
        exit.success(),
        "second --serve did not shut down cleanly: {exit}"
    );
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

#[cfg(unix)]
async fn connector_ready<T>(
    child: &mut tokio::process::Child,
    log: &std::path::Path,
    connections: &mut tokio::sync::mpsc::Receiver<T>,
) -> T {
    tokio::select! {
        exited = child.wait() => panic!("--serve exited before connector readiness: {:?}: {}", exited, std::fs::read_to_string(log).unwrap()),
        connected = timeout(Duration::from_secs(10), connections.recv()) => connected
            .unwrap_or_else(|_| panic!("--serve connector was not ready: {}", std::fs::read_to_string(log).unwrap()))
            .unwrap(),
    }
}

#[cfg(unix)]
async fn await_reply(replies: &mut tokio::sync::mpsc::Receiver<Value>, owner: &str, text: &str) {
    timeout(Duration::from_secs(10), async {
        loop {
            let reply = replies.recv().await.unwrap();
            if reply["channel_id"] == owner
                && reply["message"]
                    .as_str()
                    .is_some_and(|body| body.contains(text))
            {
                break;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("missing connector reply for {owner}: {text}"));
}

// The ACP children can be blocked on fixture files when their gateway is killed.
#[cfg(unix)]
struct ReleaseMarkers<'a> {
    root: &'a mut tempfile::TempDir,
    paths: [&'a std::path::Path; 3],
}

#[cfg(unix)]
impl Drop for ReleaseMarkers<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            // Keep the release files available even after the test unwinds.
            self.root.disable_cleanup(true);
            for path in self.paths {
                let _ = std::fs::write(path, "");
            }
            eprintln!("Retained gateway fixture at {}", self.root.path().display());
        }
    }
}
