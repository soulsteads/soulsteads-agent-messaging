//! Exercise real Workspace auth/API, two separate ACP fixture processes and the private MCP tool.
use super::*;
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use tokio::{
    net::TcpListener,
    sync::oneshot,
    task::JoinHandle,
    time::{sleep, timeout},
};

async fn boot(root: &Path, manifest: &Value) -> (oneshot::Sender<()>, JoinHandle<Result<()>>) {
    use soulsteads_messaging::{gateway::Gateway, runtime::GatewayNetwork};
    let filename = root.join("gateway.json");
    std::fs::write(&filename, serde_json::to_vec(manifest).unwrap()).unwrap();
    std::fs::set_permissions(&filename, std::fs::Permissions::from_mode(0o600)).unwrap();
    let gateway = Gateway::load(manifest.clone(), &BTreeMap::new()).unwrap();
    let config = gateway.workspace.unwrap();
    let editor = WorkspaceEditor::open(&filename, &config, BTreeMap::new(), manifest).unwrap();
    let network = GatewayNetwork::build(config.agent_network(), &gateway.agents).unwrap();
    let mut agents = Vec::new();
    let mut bindings = BTreeMap::new();
    for agent in gateway.agents {
        let mut bridge = Bridge::new_for_gateway(
            agent.config,
            BTreeMap::new(),
            agent.state.join("sessions"),
            agent.home_link,
        )
        .unwrap();
        bridge.bind_workspace_state(&agent.state).unwrap();
        if let Some(network) = &network {
            network.enroll(&agent.id, &mut bridge).unwrap();
        }
        let bridge = Arc::new(bridge);
        if let Some(network) = &network {
            network.register(&agent.id, &bridge).unwrap();
        }
        bridge.prepare_agent_tools().await.unwrap();
        bindings.insert(agent.id.clone(), bridge.clone());
        agents.push(ServiceAgent {
            id: agent.id.clone(),
            bridge,
            socket_credentials: Default::default(),
            #[cfg(feature = "platform-sdks")]
            matrix_storage: agent.state.join("matrix"),
            #[cfg(feature = "platform-sdks")]
            gateway_state: Some(agent.state),
        });
    }
    let (stop, receiver) = oneshot::channel();
    let task = tokio::spawn(async move {
        serve_agents_until(
            &agents,
            true,
            Some((config, bindings, Some(editor))),
            ProviderOrigins::default(),
            async {
                let _ = receiver.await;
                Ok(())
            },
        )
        .await
    });
    (stop, task)
}

async fn auth(client: &Client, origin: &str, key: &str) -> String {
    let login = format!("{origin}/login");
    timeout(Duration::from_secs(8), async {
        while !client
            .get(&login)
            .send()
            .await
            .is_ok_and(|r| r.status() == StatusCode::OK)
        {
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    let response = client
        .post(login)
        .header("origin", origin)
        .form(&[("access_key", key)])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned()
}

async fn request(client: &Client, origin: &str, cookie: &str, path: &str) -> Value {
    client
        .get(format!("{origin}{path}"))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}
async fn say(client: &Client, origin: &str, cookie: &str, agent: &str, text: &str) -> Value {
    let row = request(client, origin, cookie, &format!("/api/agents/{agent}/chat")).await;
    let turn = client
        .post(format!("{origin}/api/agents/{agent}/chat/turns"))
        .header("cookie", cookie)
        .header("origin", origin)
        .json(&json!({"revision":row["revision"],"text":text,"images":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(turn.status(), StatusCode::ACCEPTED);
    turn.json().await.unwrap()
}
async fn wait_turn(client: &Client, origin: &str, cookie: &str, agent: &str, turn: &Value) {
    timeout(Duration::from_secs(8), async {
        loop {
            let chat = request(client, origin, cookie, &format!("/api/agents/{agent}/chat")).await;
            if let Some(result) = chat["turns"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"] == turn["id"])
                && result["state"] != "running"
            {
                assert_eq!(result["state"], "completed", "fixture turn did not finish");
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}
fn registration(audit: &Path) -> Value {
    std::fs::read_to_string(audit)
        .unwrap()
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|record| {
            record["params"]["mcpServers"]
                .as_array()?
                .iter()
                .find(|server| server["name"] == "soulsteads_agents")
                .cloned()
        })
        .expect("missing private MCP registration in the ACP fixture audit")
}
async fn tool(client: &Client, server: &Value, name: &str, arguments: Value) -> Value {
    client.post(server["url"].as_str().unwrap())
        .header("Authorization",server["headers"][0]["value"].as_str().unwrap())
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))
        .send().await.unwrap().json().await.unwrap()
}

#[tokio::test]
async fn workspace_network_saves_exact_chats_and_routes_across_two_private_stores() {
    exercise_workspace_network(false).await;
}

#[tokio::test]
async fn workspace_network_retires_a_failed_peer_turn_before_human_recovery() {
    exercise_workspace_network(true).await;
}

async fn exercise_workspace_network(peer_error: bool) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    for dir in ["", "state", "state/builder", "state/reviewer", "work"] {
        let path = root.join(dir);
        if !dir.is_empty() {
            std::fs::create_dir(&path).unwrap();
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let builder_audit = root.join("builder.jsonl");
    let reviewer_audit = root.join("reviewer.jsonl");
    let held = root.join("held");
    let release = root.join("release");
    let builder_script = root.join("builder-script.json");
    let reviewer_script = root.join("reviewer-script.json");
    std::fs::write(&builder_script,json!([
        {"text":"Warm builder","stopReason":"end_turn"},
        {"text":"Builder completed","startedFile":held,"releaseFile":release,"stopReason":"end_turn"}
    ]).to_string()).unwrap();
    std::fs::write(
        &reviewer_script,
        json!([
            {"text":"Warm reviewer","stopReason":"end_turn"},
            {"text":"Reviewer attached","stopReason":"end_turn"},
            {"text":"Scoped peer reply","stopReason":"end_turn","error":peer_error},
            {"text":"Human turn after peer","stopReason":"end_turn"}
        ])
        .to_string(),
    )
    .unwrap();
    let profile = |audit: &Path, script: &Path, name: &str| {
        json!({"defaultBackend":"codex","backends":{"codex":{
            "command":fixture_path::acp_fixture(),"args":[],
            "env":{"ACP_FIXTURE_RPC_AUDIT":audit,"ACP_FIXTURE_MATRIX_SCRIPT":script,"ACP_FIXTURE_MATRIX_COUNTER":root.join(name)}
        },"opencode":{"command":fixture_path::acp_fixture(),"args":[]}}})
    };
    let initial = json!({"stateDir":root.join("state"),"agents":[
        {"id":"builder","config":{"rateLimitSeconds":0,"acp":profile(&builder_audit,&builder_script,"builder-count")}},
        {"id":"reviewer","config":{"rateLimitSeconds":0,"acp":profile(&reviewer_audit,&reviewer_script,"reviewer-count")}}
    ],"privateWorkspace":{"directory":root.join("work"),"owner":"fixture-owner","origin":origin,
        "browserLogin":true,"agents":["builder","reviewer"]}});
    let key = soulsteads_messaging::workspace::issue_access_key(&root.join("work"), false).unwrap();
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let (stop, task) = boot(&root, &initial).await;
    let cookie = auth(&client, &origin, &key).await;
    let builder = say(&client, &origin, &cookie, "builder", "First builder turn").await;
    wait_turn(&client, &origin, &cookie, "builder", &builder).await;
    let reviewer = say(&client, &origin, &cookie, "reviewer", "First reviewer turn").await;
    wait_turn(&client, &origin, &cookie, "reviewer", &reviewer).await;
    let settings = request(&client, &origin, &cookie, "/api/configuration").await;
    let settings = client
        .patch(format!("{origin}/api/configuration"))
        .header("cookie", &cookie)
        .header("origin", &origin)
        .json(&json!({"kind":"backend","revision":settings["revision"],
            "agent":"reviewer","backend":"opencode"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(settings["agents"][1]["defaultBackend"], "opencode");
    assert_eq!(
        settings["agentNetwork"]["candidates"][1]["backend"],
        "codex"
    );
    assert_eq!(settings["agentNetwork"]["supported"], true);
    assert_eq!(
        settings["agentNetwork"]["candidates"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let mut edit = json!({"kind":"agentNetwork","revision":settings["revision"],
    "network":{"enabled":true,"peers":[
        {"agent":"builder","conversation":builder["conversation"],"backend":"codex","allowedSenders":[]},
        {"agent":"reviewer","conversation":reviewer["conversation"],"backend":"codex","allowedSenders":["builder"]}
    ]}});
    let mut wrong = edit.clone();
    wrong["network"]["peers"][0]["conversation"] = reviewer["conversation"].clone();
    let mut wrong_backend = edit.clone();
    wrong_backend["network"]["peers"][1]["backend"] = "opencode".into();
    for (cookie, request, expected) in [
        ("", &edit, StatusCode::UNAUTHORIZED),
        (cookie.as_str(), &wrong, StatusCode::UNPROCESSABLE_ENTITY),
        (
            cookie.as_str(),
            &wrong_backend,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (cookie.as_str(), &edit, StatusCode::OK),
    ] {
        let response = client
            .patch(format!("{origin}/api/configuration"))
            .header("cookie", cookie)
            .header("origin", &origin)
            .json(request)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    edit["network"]["enabled"] = false.into();
    assert_eq!(
        client
            .patch(format!("{origin}/api/configuration"))
            .header("cookie", &cookie)
            .header("origin", &origin)
            .json(&edit)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(root.join("gateway.json")).unwrap()).unwrap();
    assert_eq!(
        manifest["privateWorkspace"]["agentNetwork"]["enabled"],
        true
    );
    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    let (stop, task) = boot(&root, &manifest).await;
    let cookie = auth(&client, &origin, &key).await;
    let reviewer_turn = say(&client, &origin, &cookie, "reviewer", "Attach recipient").await;
    wait_turn(&client, &origin, &cookie, "reviewer", &reviewer_turn).await;
    let builder_turn = say(&client, &origin, &cookie, "builder", "Hold caller").await;
    timeout(Duration::from_secs(8), async {
        while !held.exists() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let recipient = registration(&reviewer_audit);
    let caller = registration(&builder_audit);
    assert_ne!(recipient["url"], caller["url"]);
    let visible = tool(&client, &caller, "list_agents", json!({})).await;
    assert_eq!(
        visible["result"]["structuredContent"]["agents"],
        json!([{"id":"reviewer","name":"reviewer","state":"attached"}])
    );
    let inactive = tool(&client, &recipient, "list_agents", json!({})).await;
    assert_eq!(inactive["error"]["code"], -32003);
    let reply = tool(
        &client,
        &caller,
        "ask_agent",
        json!({"recipient":"reviewer","text":"Give your short reply"}),
    )
    .await;
    if peer_error {
        assert_eq!(reply["error"]["code"], -32005, "{reply}");
        let turn = say(&client, &origin, &cookie, "reviewer", "Resume human chat").await;
        wait_turn(&client, &origin, &cookie, "reviewer", &turn).await;
    } else {
        assert!(
            reply["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .contains("Scoped peer reply"),
            "{reply}"
        );
    }
    let repeat = tool(
        &client,
        &caller,
        "ask_agent",
        json!({"recipient":"reviewer","text":"Second ask"}),
    )
    .await;
    assert_eq!(repeat["error"]["code"], -32001);
    std::fs::write(release, "release").unwrap();
    wait_turn(&client, &origin, &cookie, "builder", &builder_turn).await;
    let after = tool(&client, &caller, "list_agents", json!({})).await;
    assert_eq!(after["error"]["code"], -32003);
    assert!(root.join("state/builder/sessions.json").is_file());
    assert!(root.join("state/reviewer/sessions.json").is_file());
    stop.send(()).unwrap();
    timeout(Duration::from_secs(8), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
