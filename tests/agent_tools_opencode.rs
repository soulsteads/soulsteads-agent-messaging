#![cfg(feature = "agent-network")]

use soulsteads_messaging::{config, runtime::{Bridge, Event, Sink}};
use std::sync::Arc;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::{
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
async fn opencode_registration_is_exactly_owned_and_active_root_can_call_it() {
    let root = tempfile::tempdir().unwrap();
    let audit = root.path().join("rpc.jsonl");
    let script = root.path().join("script.json");
    let held_started = root.path().join("held-started");
    let held_release = root.path().join("held-release");
    std::fs::write(&script, json!([{"text":"builder held","startedFile":held_started,"releaseFile":held_release,"stopReason":"end_turn"}]).to_string()).unwrap();
    let settings = json!({
        "rateLimitSeconds": 0,
        "sessionStorePath": root.path().join("store.json"),
        "acp": {"defaultBackend":"opencode", "backends": {
            "opencode":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],"env":{"ACP_FIXTURE_RPC_AUDIT":audit,"ACP_FIXTURE_MATRIX_SCRIPT":script,"ACP_FIXTURE_MATRIX_COUNTER":root.path().join("counter")}},
            "codex":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],"env":{"ACP_FIXTURE_RPC_AUDIT":audit}}
        }},
        "agentMessaging":{"enabled":true,"tools":{"enabled":true,"harness":"opencode"},"agents":[
            {"id":"builder","name":"Builder","target":{"platform":"web","context":"builder","backend":"opencode"},"allowedSenders":[]},
            {"id":"wrong","name":"Wrong backend","target":{"platform":"web","context":"wrong-backend","backend":"codex"},"allowedSenders":[]}
        ]},
        "web":{"enabled":true},
        "matrix":{"enabled":false},"telegram":{"enabled":false},"mattermost":{"enabled":false},
        "discord":{"enabled":false},"slack":{"enabled":false},"whatsapp":{"enabled":false}
    });
    let cfg = config::load(&settings.to_string(), &Default::default()).unwrap();
    let bridge = Arc::new(Bridge::new(cfg, Default::default(), root.path().join("sessions")).unwrap());
    bridge.prepare_agent_tools().await.unwrap();
    let client = reqwest::Client::new();
    let turn = message(&bridge, "builder", "hello");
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
    assert_eq!(opened.len(), 1);
    let registration = &opened[0]["params"]["mcpServers"][0];
    assert_eq!(
        registration["name"], "soulsteads_agents",
        "exact configured OpenCode owner receives registration"
    );
    let response = client.post(registration["url"].as_str().unwrap())
        .header("Authorization", registration["headers"][0]["value"].as_str().unwrap())
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_agents","arguments":{}}}))
        .send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(
        response["result"]["structuredContent"]["agents"],
        json!([]),
        "active registered endpoint returns a permission-filtered roster, never self: {response}"
    );
    std::fs::write(&held_release, "release").unwrap();
    done(turn).await;
    let revoked = client.post(registration["url"].as_str().unwrap())
        .header("Authorization", registration["headers"][0]["value"].as_str().unwrap())
        .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_agents","arguments":{}}}))
        .send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(
        revoked["error"]["code"], -32003,
        "completed root must revoke endpoint scope"
    );
    for owner in ["wrong-backend", "unregistered"] {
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
    assert_eq!(opened.len(), 3);
    assert_eq!(
        opened[1]["params"]["mcpServers"],
        json!([]),
        "wrong backend target must not receive tools"
    );
    assert_eq!(
        opened[2]["params"]["mcpServers"],
        json!([]),
        "unregistered context must not receive tools"
    );
}
