use async_trait::async_trait;
use serde_json::{Value, json};
use soulsteads_messaging::{
    config,
    runtime::{Bridge, Event, Sink},
    store::Store,
};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::Mutex;

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<Value>>>);
#[async_trait]
impl Sink for Recorder {
    fn owned(&self) -> Option<Arc<dyn Sink>> {
        Some(Arc::new(self.clone()))
    }
    async fn emit(&self, value: Value) -> anyhow::Result<()> {
        self.0.lock().await.push(value);
        Ok(())
    }
}
fn event(text: &str) -> Event {
    let mut event = Event::web("picker", text);
    event.platform = "matrix".into();
    event.room = "!picker:localhost".into();
    event.thread = "$thread".into();
    event
}
fn rpc(path: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[tokio::test]
async fn matrix_backend_picker_reports_known_unavailable_choices_without_switching() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let store_path = root.join("store.json");
    let audit = root.join("codex-audit.jsonl");
    let missing_pi = root.join("fixture-private-missing-pi");
    let cfg = config::load(&json!({
        "rateLimitSeconds":0, "sessionStorePath":store_path,
        "acp":{"defaultBackend":"codex","backends":{
            "codex":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],
                "env":{"ACP_FIXTURE_RPC_AUDIT":audit}},
            "pi":{"command":"builtin:pi","args":[],"env":{"PI_PATH":missing_pi}},
            "soulsteads":null
        }}
    }).to_string(), &BTreeMap::new()).unwrap();
    let bridge = Bridge::new(cfg, BTreeMap::new(), root.join("workspace")).unwrap();
    let sink = Recorder::default();
    bridge.handle(event("/bridge-config soulsteads"), &sink).await.unwrap();
    assert!(!audit.exists(), "configuration status must not start an adapter");
    let status = sink.0.lock().await[0]["text"].as_str().unwrap().to_owned();
    assert!(status.contains("soulsteads: not configured"), "{status}");
    assert!(status.contains("Private Workspace Configuration"), "{status}");
    assert!(status.to_ascii_lowercase().contains("read-only"), "{status}");
    assert!(status.contains("/bridge-config soulsteads endpoint"), "{status}");
    bridge.handle(event("/bridge-config"), &sink).await.unwrap();
    bridge.handle(event("/bridge-config soulsteads model"), &sink).await.unwrap();
    bridge.handle(event("/bridge-config soulsteads launcher"), &sink).await.unwrap();
    let recorded = sink.0.lock().await;
    let menu_events: Vec<_> = recorded.iter().filter(|event| event["configurationMenu"] == true).collect();
    assert_eq!(menu_events.len(), 4);
    let summary = menu_events[1]["text"].as_str().unwrap();
    for name in ["opencode", "codex", "claude", "pi", "copilot", "soulsteads"] {
        assert!(summary.contains(&format!("/bridge-config {name}")), "{summary}");
    }
    assert!(summary.contains("LLM/model and sign-in are not verified"), "{summary}");
    assert!(summary.len() < 1000, "{summary}");
    assert!(menu_events[2]["text"].as_str().unwrap().contains("enrolled endpoint/model preset"));
    assert!(menu_events[3]["text"].as_str().unwrap().contains("acp.backends.soulsteads.command"));
    assert!(menu_events.iter().all(|event| event["configurationMenu"] == true));
    drop(menu_events);
    drop(recorded);
    assert!(!audit.exists(), "menu navigation must not launch a backend");
    bridge.handle(event("/backend list"), &sink).await.unwrap();
    assert!(!audit.exists(), "listing must not start the selected adapter");
    let list = sink.0.lock().await.iter().rev().find(|event| event["type"] == "notice")
        .unwrap()["text"].as_str().unwrap().to_owned();
    assert!(list.contains("Backend: codex"), "{list}");
    assert!(list.contains("Configured (not verified): opencode, codex"), "{list}");
    assert!(list.contains("pi (configured Pi executable unavailable)"), "{list}");
    assert!(list.contains("soulsteads (not configured)"), "{list}");
    assert!(!list.contains("fixture-private"), "{list}");

    bridge.handle(event("/backend codex"), &sink).await.unwrap();
    let original = std::fs::read(&store_path).unwrap();
    let before = rpc(&audit).len();
    for (name, hint) in [
        ("soulsteads", "acp.backends.soulsteads.command"),
        ("pi", "acp.backends.pi.env.PI_PATH"),
        ("fixture-private-unknown", "Use /backend list"),
    ] {
        assert!(bridge.handle(event(&format!("/backend {name}")), &sink).await.is_err());
        let events = sink.0.lock().await;
        let notice = events.iter().rev()
            .find(|event| event["type"] == "notice").unwrap()["text"].as_str().unwrap();
        assert!(notice.contains(hint) && notice.contains("previous selection"), "{notice}");
        assert!(notice.contains("/bridge-config"), "{notice}");
        assert!(!notice.contains("fixture-private"), "{notice}");
    }
    assert_eq!(std::fs::read(&store_path).unwrap(), original);
    assert_eq!(rpc(&audit).len(), before, "no tool was sent to the current backend");
    bridge.handle(event("/backend status"), &sink).await.unwrap();
    assert!(sink.0.lock().await.iter().rev().any(|event|
        event["text"].as_str().is_some_and(|text| text.starts_with("Backend: codex\n"))));
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn matrix_backend_picker_explains_saved_workspace_mismatch_without_rebinding() {
    for isolate in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let store_path = root.join("store.json");
        let old = root.join("fixture-private-old-workspace");
        std::fs::create_dir(&old).unwrap();
        let cfg = config::load(&json!({
            "rateLimitSeconds":0,"sessionStorePath":store_path,
            "matrix":{"threadIsolation":isolate},
            "acp":{"defaultBackend":"codex","command":env!("CARGO_BIN_EXE_acp-fixture"),
                "args":[],"backendId":"new-opencode",
                "backends":{"codex":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[]}}}
        }).to_string(), &BTreeMap::new()).unwrap();
        let bridge = Bridge::new(cfg, BTreeMap::new(), root.join("workspace")).unwrap();
        let sink = Recorder::default();
        bridge.handle(event("/backend codex"), &sink).await.unwrap();
        let input = event("/backend opencode");
        Store::new(&store_path).set(soulsteads_messaging::store::Entry {
            connector:"matrix".into(), thread_id:bridge.context(&input), session_id:"retained".into(),
            cwd:old.display().to_string(), backend_id:"old-opencode;agent-home:retained".into(),
            updated_at:"2026-01-01T00:00:00Z".into(), backend:"opencode".into(),
        }, false).unwrap();
        let original = std::fs::read(&store_path).unwrap();
        assert!(bridge.handle(input, &sink).await.is_err());
        assert_eq!(std::fs::read(&store_path).unwrap(), original);
        let events = sink.0.lock().await;
        let notice = events.iter().rev()
            .find(|event| event["type"] == "notice").unwrap()["text"].as_str().unwrap();
        assert!(notice.contains("saved session's backend identity no longer matches"), "{notice}");
        assert!(notice.contains("separate allowed") && notice.contains("histories were preserved"), "{notice}");
        assert!(notice.contains("Requested backend: opencode") && notice.contains("Current backend: codex"), "{notice}");
        assert!(!notice.contains("workspace no longer matches"), "{notice}");
        assert_eq!(notice.contains("new isolated Matrix thread"), isolate, "{notice}");
        assert!(!notice.contains("fixture-private") && !notice.contains("/clear"), "{notice}");
        drop(events);
        bridge.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn backend_switch_distinguishes_identity_workspace_and_both_without_leaking_values() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let home = root.join("fixture-private-home");
    let old_home = root.join("fixture-private-old-home");
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&old_home).unwrap();
    let store_path = root.join("store.json");
    let audit = root.join("opencode-audit.jsonl");
    let exe = env!("CARGO_BIN_EXE_acp-fixture");
    let cfg = config::load(&json!({
        "rateLimitSeconds":0, "sessionStorePath":store_path,
        "acp":{"defaultBackend":"codex","command":exe,"args":[],
            "backendId":"fixture-private-configured-id","agentHome":home,
            "env":{"ACP_FIXTURE_RPC_AUDIT":audit},
            "backends":{"codex":{"command":exe,"args":[],"agentHome":""}}}
    }).to_string(), &BTreeMap::new()).unwrap();
    let bridge = Bridge::new(cfg, BTreeMap::new(), root.join("workspace")).unwrap();
    let sink = Recorder::default();
    let input = event("/backend opencode");
    let context = bridge.context(&input);
    bridge.handle(input.clone(), &sink).await.unwrap();
    bridge.handle(event("/backend codex"), &sink).await.unwrap();
    let store = Store::new(&store_path);
    let saved = store.get("matrix", &context, "opencode").unwrap().unwrap();
    let before = rpc(&audit).len();

    for (identity_differs, workspace_differs, expected) in [
        (true, false, "saved session's backend identity no longer matches"),
        (false, true, "saved session's workspace no longer matches"),
        (true, true, "Both the saved backend identity and workspace no longer match"),
    ] {
        let mut entry = saved.clone();
        if identity_differs {
            entry.backend_id = "fixture-private-old-id".into();
        }
        if workspace_differs {
            entry.cwd = old_home.to_string_lossy().into_owned();
        }
        store.set(entry, false).unwrap();
        let persisted = std::fs::read(&store_path).unwrap();
        assert!(bridge.handle(input.clone(), &sink).await.is_err());
        let events = sink.0.lock().await;
        let notice = events.iter().rev().find(|event| event["type"] == "notice")
            .unwrap()["text"].as_str().unwrap();
        assert!(notice.contains(expected), "{notice}");
        assert!(notice.contains("Requested backend: opencode"), "{notice}");
        assert!(notice.contains("Current backend: codex"), "{notice}");
        assert!(notice.contains("histories were preserved"), "{notice}");
        assert!(!notice.contains("fixture-private") && !notice.contains("/clear"), "{notice}");
        drop(events);
        assert_eq!(std::fs::read(&store_path).unwrap(), persisted);
        assert_eq!(bridge.selected("matrix", &context).unwrap(), "codex");
        assert_eq!(rpc(&audit).len(), before, "mismatched saved session must not start a backend");
    }
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn selected_pi_request_failure_reports_prompt_stage_without_raw_error() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let store_path = root.join("store.json");
    let script = root.join("script.json");
    std::fs::write(&script, json!([{"error":true}]).to_string()).unwrap();
    let exe = env!("CARGO_BIN_EXE_acp-fixture");
    let cfg = config::load(&json!({
        "rateLimitSeconds":0, "sessionStorePath":store_path,
        "acp":{"defaultBackend":"codex","backends":{
            "pi":{"command":exe,"args":[],"env":{
                "ACP_FIXTURE_MATRIX_SCRIPT":script,
                "ACP_FIXTURE_MATRIX_COUNTER":root.join("count")
            }}
        }}
    }).to_string(), &BTreeMap::new()).unwrap();
    let bridge = Bridge::new(cfg, BTreeMap::new(), root.join("workspace")).unwrap();
    let sink = Recorder::default();
    bridge.handle(event("/backend pi"), &sink).await.unwrap();
    let original = std::fs::read(&store_path).unwrap();
    assert!(bridge.handle(event("hello"), &sink).await.is_err());
    let events = sink.0.lock().await;
    let error = events.iter().rev().find(|event| event["type"] == "error")
        .unwrap()["message"].as_str().unwrap();
    assert!(error.contains("Backend: pi. Stage: Processing the request"), "{error}");
    assert!(error.contains("authentication required (ACP -32000)"), "{error}");
    assert!(error.contains("/bridge-config"), "{error}");
    assert!(!error.contains("fixture failure"), "{error}");
    drop(events);
    assert_eq!(std::fs::read(&store_path).unwrap(), original);
    bridge.shutdown().await.unwrap();
}

#[tokio::test]
async fn backend_switch_contract_is_shared_by_the_chat_connectors() {
    for platform in ["discord", "slack", "mattermost", "telegram", "whatsapp"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let store_path = root.join("store.json");
        let audit = root.join("codex-audit.jsonl");
        let missing = root.join("fixture-private-missing");
        let exe = env!("CARGO_BIN_EXE_acp-fixture");
        let cfg = config::load(&json!({
            "rateLimitSeconds":0, "sessionStorePath":store_path,
            "discord":{"allowedChannels":["123456789012345678"]},
            "acp":{"defaultBackend":"opencode","command":exe,"args":[],
                "backendId":"current-opencode","backends":{
                    "codex":{"command":exe,"args":[],"env":{"ACP_FIXTURE_RPC_AUDIT":audit}},
                    "claude":{"command":missing,"args":[]},
                    "copilot":{"command":"fixture-private-absent-acp-command-74d0","args":[]}
                }}
        }).to_string(), &BTreeMap::new()).unwrap();
        let bridge = Bridge::new(cfg, BTreeMap::new(), root.join("workspace")).unwrap();
        let incoming = |text: &str| {
            let mut input = Event::web("picker", text);
            input.platform = platform.into();
            if platform == "discord" {
                input.direct = false;
                input.room = "123456789012345678".into();
            }
            input.mentioned = true;
            input
        };
        let sink = Recorder::default();
        for command in [
            "/bridge-config", "/bridge_config pi", "/bridge-config pi endpoint",
            "/bridge-config pi auth", "/bridge-config pi launcher", "/bridge-config codex model",
            "/bridge-config soulsteads endpoint", "/bridge-config fixture-private-argument",
            "/bridge-config pi auth fixture-private-argument", "/bridge-config codex status",
            "/bridge-config soulsteads status",
        ] {
            bridge.handle(incoming(command), &sink).await.unwrap();
        }
        assert!(!audit.exists(), "{platform}: configuration menu launched an adapter");
        let recorded = sink.0.lock().await;
        let responses: Vec<_> = recorded.iter().filter(|event| event["configurationMenu"] == true).collect();
        assert_eq!(responses.len(), 11, "{platform}");
        let prefix = if platform == "telegram" { "/bridge_config" } else { "/bridge-config" };
        let summary = responses[0]["text"].as_str().unwrap();
        for name in ["opencode", "codex", "claude", "pi", "copilot", "soulsteads"] {
            assert!(summary.contains(&format!("{prefix} {name}")), "{platform}: {summary}");
        }
        assert!(summary.contains("LLM/model and sign-in are not verified"), "{summary}");
        let pi = responses[1]["text"].as_str().unwrap();
        for option in ["model", "endpoint", "auth", "launcher", "status"] {
            assert!(pi.contains(&format!("{prefix} pi {option}")), "{platform}: {pi}");
        }
        assert!(responses[2]["text"].as_str().unwrap().contains("models.json"));
        assert!(responses[3]["text"].as_str().unwrap().contains("environment mapping"));
        assert!(responses[4]["text"].as_str().unwrap().contains("acp.backends.pi.env.PI_PATH"));
        let model = responses[5]["text"].as_str().unwrap();
        assert!(model.contains("/backend codex") && model.contains("Model ID or Reasoning effort ID"), "{model}");
        assert!(responses[6]["text"].as_str().unwrap().contains("Private Workspace chat"));
        assert!(responses[7]["text"].as_str().unwrap().contains(&format!("Usage: {prefix}")));
        assert!(responses[8]["text"].as_str().unwrap().contains(&format!("Usage: {prefix}")));
        assert!(responses[9]["text"].as_str().unwrap().contains("LLM/model, endpoint and authentication are not verified"));
        assert!(responses[10]["text"].as_str().unwrap().contains("acp.backends.soulsteads.command"));
        assert!(responses.iter().all(|item| item["configurationMenu"] == true));
        assert!(!responses.iter().any(|item| item["text"].as_str().is_some_and(|text|
            text.contains("fixture-private"))), "{platform}");
        drop(responses);
        drop(recorded);
        bridge.handle(incoming("/backend list"), &sink).await.unwrap();
        assert!(!audit.exists(), "{platform}: list launched an adapter");
        assert!(sink.0.lock().await.iter().any(|item| item["text"]
            .as_str().is_some_and(|text| text.contains("Backend: opencode")
                && text.contains("Configured (not verified): opencode, codex")
                && text.contains("claude (launcher unavailable)")
                && !text.contains("fixture-private"))), "{platform}");

        let context = bridge.context(&incoming(""));
        bridge.handle(incoming("/backend codex"), &sink).await.unwrap();
        assert_eq!(bridge.selected(platform, &context).unwrap(), "codex", "{platform}");
        assert!(audit.exists(), "{platform}: successful switch never started Codex");
        Store::new(&store_path).set(soulsteads_messaging::store::Entry {
            connector:platform.into(), thread_id:context.clone(), session_id:"retained".into(),
            cwd:root.display().to_string(), backend_id:"old-opencode;agent-home:retained".into(),
            updated_at:"2026-01-01T00:00:00Z".into(), backend:"opencode".into(),
        }, false).unwrap();
        let initial = std::fs::read(&store_path).unwrap();
        for (name, hint) in [
            ("claude", "configured backend launcher is unavailable"),
            ("soulsteads", "acp.backends.soulsteads.command"),
            ("copilot", "Check the gateway logs"),
            ("fixture-private-unknown", "Use /backend list"),
            ("opencode", "separate allowed conversation"),
        ] {
            assert!(bridge.handle(incoming(&format!("/backend {name}")), &sink).await.is_err(), "{platform}: {name}");
            let events = sink.0.lock().await;
            let response = events.iter().rev()
                .find(|event| event["type"] == "response").unwrap()["text"].as_str().unwrap();
            assert!(response.contains(hint) && response.contains("histories were preserved"), "{platform}: {response}");
            assert!(response.contains("Current backend: codex"), "{platform}: {response}");
            assert!(!response.contains("fixture-private") && !response.contains("/clear"), "{platform}: {response}");
        }
        let calls_before_config = rpc(&audit).len();
        bridge.handle(incoming("/bridge-config opencode"), &sink).await.unwrap();
        assert_eq!(rpc(&audit).len(), calls_before_config, "{platform}");
        assert_eq!(std::fs::read(&store_path).unwrap(), initial, "{platform}");
        assert_eq!(bridge.selected(platform, &context).unwrap(), "codex", "{platform}");
        assert!(!rpc(&audit).iter().any(|row| row["method"] == "session/prompt"), "{platform}");
        bridge.shutdown().await.unwrap();
    }
}

#[derive(Clone, Default)]
struct FailBackendReplyOnce {
    recorded: Recorder,
    failed_selection: Arc<std::sync::atomic::AtomicBool>,
    failed_status: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait]
impl Sink for FailBackendReplyOnce {
    fn owned(&self) -> Option<Arc<dyn Sink>> {
        Some(Arc::new(self.clone()))
    }

    async fn emit(&self, value: Value) -> anyhow::Result<()> {
        if value["type"] == "response"
            && value["text"] == "Backend selected: codex"
            && !self.failed_selection.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            // The switch can already be committed when a connector loses
            // the success acknowledgement.
            anyhow::bail!("fixture-private lost confirmation");
        }
        if value["text"].as_str().is_some_and(|text| text.starts_with("Backend: codex\n"))
            && !self.failed_status.swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            anyhow::bail!("fixture-private lost status");
        }
        self.recorded.emit(value).await
    }
}

#[tokio::test]
async fn backend_confirmation_delivery_failure_preserves_committed_selection() {
    for platform in ["matrix", "discord", "slack", "mattermost", "telegram", "whatsapp", "web"] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let store_path = root.join("store.json");
        let audit = root.join("codex-audit.jsonl");
        let exe = env!("CARGO_BIN_EXE_acp-fixture");
        let cfg = config::load(&json!({
            "rateLimitSeconds":0, "sessionStorePath":store_path,
            "discord":{"allowedChannels":["123456789012345678"]},
            "acp":{"defaultBackend":"opencode","command":exe,"args":[],
                "backendId":"current-opencode","backends":{
                    "codex":{"command":exe,"args":[],"env":{"ACP_FIXTURE_RPC_AUDIT":audit}}
                }}
        }).to_string(), &BTreeMap::new()).unwrap();
        let bridge = Bridge::new(cfg, BTreeMap::new(), root.join("workspace")).unwrap();
        let incoming = |text: &str| {
            let mut input = if platform == "matrix" {
                event(text)
            } else {
                Event::web("picker", text)
            };
            input.platform = platform.into();
            if platform == "discord" {
                input.direct = false;
                input.room = "123456789012345678".into();
            }
            input.mentioned = true;
            input
        };
        let sink = FailBackendReplyOnce::default();
        let context = bridge.context(&incoming(""));
        bridge.handle(incoming("/backend opencode"), &sink).await.unwrap();
        let original = Store::new(&store_path).get(platform, &context, "opencode").unwrap().unwrap();
        assert_eq!(bridge.selected(platform, &context).unwrap(), "opencode");
        assert!(bridge.handle(incoming("/backend codex"), &sink).await.is_err(), "{platform}");
        assert!(sink.failed_selection.load(std::sync::atomic::Ordering::SeqCst), "{platform}");
        assert_eq!(bridge.selected(platform, &context).unwrap(), "codex", "{platform}");
        assert!(Store::new(&store_path).get(platform, &context, "codex").unwrap().is_some(), "{platform}");
        let retained = Store::new(&store_path).get(platform, &context, "opencode").unwrap().unwrap();
        assert_eq!(retained.session_id, original.session_id, "{platform}");
        assert_eq!(retained.backend_id, original.backend_id, "{platform}");

        let persisted = std::fs::read(&store_path).unwrap();
        let before = rpc(&audit).len();
        assert!(bridge.handle(incoming("/backend status"), &sink).await.is_err(), "{platform}");
        assert!(sink.failed_status.load(std::sync::atomic::Ordering::SeqCst), "{platform}");
        assert_eq!(bridge.selected(platform, &context).unwrap(), "codex", "{platform}");
        bridge.handle(incoming("/backend status"), &sink).await.unwrap();
        assert_eq!(std::fs::read(&store_path).unwrap(), persisted, "{platform}");
        assert_eq!(rpc(&audit).len(), before, "{platform}: status must not start an adapter");
        let events = sink.recorded.0.lock().await;
        assert!(events.iter().any(|e| e["text"].as_str().is_some_and(|text|
            text.contains("Backend selection was saved") && text.contains("/backend status"))), "{platform}: {events:?}");
        assert!(events.iter().any(|e| e["text"].as_str().is_some_and(|text| text.contains("Backend status could not be delivered"))), "{platform}");
        assert!(events.iter().any(|e| e["text"].as_str().is_some_and(|text| text.starts_with("Backend: codex\n"))), "{platform}");
        assert!(!events.iter().any(|e| e["text"].as_str().is_some_and(|text|
            text.contains("Backend switch failed") || text.contains("fixture-private"))), "{platform}: {events:?}");
        drop(events);
        bridge.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn selecting_pi_recovers_a_missing_session_after_restart() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let workspace = root.join("workspace");
    let store_path = root.join("store.json");
    let cfg = config::load(&json!({
        "rateLimitSeconds": 0,
        "sessionStorePath": store_path,
        "acp": {"backends":{"pi":{
            "command":env!("CARGO_BIN_EXE_pi-acp-rust"),"args":[],
            "env":{"PI_PATH":env!("CARGO_BIN_EXE_acp-fixture"),"ACP_PI_FIXTURE":"1","PI_CODING_AGENT_DIR":root.join("pi"),"PI_FIXTURE_AUDIT":root.join("pi-audit.jsonl")}
        }}}
    }).to_string(), &BTreeMap::new()).unwrap();
    let mut input = event("/backend pi");
    input.platform = "telegram".into();
    let sink = Recorder::default();
    let bridge = Bridge::new(cfg.clone(), BTreeMap::new(), workspace.clone()).unwrap();
    let context = bridge.context(&input);
    bridge.handle(input.clone(), &sink).await.unwrap();
    let store = Store::new(store_path);
    let mut entry = store.get("telegram", &context, "pi").unwrap().unwrap();
    let missing = "00000000-0000-4000-8000-000000000001";
    entry.session_id = missing.into();
    store.set(entry, true).unwrap();
    drop(bridge);

    let bridge = Bridge::new(cfg, BTreeMap::new(), workspace).unwrap();
    let sink = Recorder::default();
    let mut model_request = input.clone();
    model_request.text = "/model".into();
    assert!(bridge.handle(model_request, &sink).await.is_err());
    assert_eq!(
        store
            .get("telegram", &context, "pi")
            .unwrap()
            .unwrap()
            .session_id,
        missing
    );
    bridge.handle(input, &sink).await.unwrap();
    assert!(
        sink.0
            .lock()
            .await
            .iter()
            .any(|event| event["text"] == "Backend selected: pi")
    );
    assert_ne!(
        store
            .get("telegram", &context, "pi")
            .unwrap()
            .unwrap()
            .session_id,
        missing
    );
}

#[tokio::test]
async fn nondefault_picker_uses_selected_backend_and_switch_invalidates_cached_selection() {
    for backend in ["codex", "claude"] {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join(backend);
        std::fs::create_dir(&project).unwrap();
        let history = root.path().join("history");
        std::fs::write(&history, format!("{backend}-private-history")).unwrap();
        let audit = root.path().join("selected-rpc");
        let default_audit = root.path().join("default-rpc");
        let executable = env!("CARGO_BIN_EXE_acp-fixture");
        let cfg = config::load(&json!({
            "rateLimitSeconds":0,"sessionStorePath":root.path().join("store.json"),
            "matrix":{"respondToAllMessages":true},"sessionPicker":{"enabled":true},
            "acp":{"command":executable,"args":[],"backendId":"default-identity",
                "env":{"ACP_FIXTURE_RPC_AUDIT":default_audit},
                "backends":{backend:{"command":executable,"args":[],"backendId":"selected-identity",
                    "env":{"ACP_FIXTURE_PROJECT_DIR":project,"ACP_FIXTURE_HISTORY_FILE":history,
                        "ACP_FIXTURE_RPC_AUDIT":audit}}}}
        }).to_string(), &BTreeMap::new()).unwrap();
        let workspace = root.path().join("sessions");
        let bridge = Bridge::new(cfg.clone(), BTreeMap::new(), workspace.clone()).unwrap();
        let sink = Recorder::default();
        let context = bridge.context(&event(""));
        let store = Store::new(root.path().join("store.json"));
        bridge
            .handle(event("/backend opencode"), &sink)
            .await
            .unwrap();
        let original = store.get("matrix", &context, "opencode").unwrap().unwrap();
        bridge
            .handle(event(&format!("/backend {backend}")), &sink)
            .await
            .unwrap();
        let original_selected = store.get("matrix", &context, backend).unwrap().unwrap();
        let default_before = rpc(&default_audit).len();
        for command in ["/p", "/p 1", "/s 1", "/r", "/m 1"] {
            bridge.handle(event(command), &sink).await.unwrap();
        }
        assert_eq!(
            rpc(&default_audit).len(),
            default_before,
            "picker must never contact the default backend"
        );
        let attached = store.get("matrix", &context, backend).unwrap().unwrap();
        assert_eq!(attached.cwd, project.to_string_lossy());
        assert_eq!(attached.backend_id, "selected-identity");
        assert_eq!(
            store
                .get("matrix", &context, "opencode")
                .unwrap()
                .unwrap()
                .session_id,
            original.session_id
        );
        let rows = rpc(&audit);
        assert!(rows.iter().any(|r| r["method"] == "session/list"));
        let loaded: Vec<_> = rows
            .iter()
            .filter(|r| r["method"] == "session/load")
            .collect();
        assert!(
            loaded.len() >= 3,
            "attach/reload/mirror must each load history"
        );
        for row in loaded {
            assert_eq!(row["params"]["cwd"], project.to_string_lossy().as_ref());
            assert_eq!(row["params"]["sessionId"], "fixture");
        }
        assert!(!rows.iter().any(|r| r["method"] == "session/prompt"));
        assert!(sink.0.lock().await.iter().any(|r| {
            r["text"].as_str().is_some_and(|t| {
                t.contains("Mirror mode on:") && t.contains(&format!("{backend}-private-history"))
            })
        }));
        let selected_before_switch = rows.len();
        bridge
            .handle(event("/backend opencode"), &sink)
            .await
            .unwrap();
        let selected_after_switch = rpc(&audit).len();
        assert!(selected_after_switch >= selected_before_switch);
        let replies_before = sink.0.lock().await.len();
        bridge.handle(event("/s 1"), &sink).await.unwrap();
        let after_switch = sink.0.lock().await[replies_before..].to_vec();
        assert!(
            after_switch.iter().any(|r| {
                r["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("No project selected"))
            }),
            "backend switch reused stale picker: {after_switch:?}"
        );
        assert_eq!(bridge.poll_mirrors().await.unwrap(), 0);
        assert_eq!(
            rpc(&audit).len(),
            selected_after_switch,
            "invalidated picker and mirror cannot reopen the former backend"
        );
        assert_eq!(
            store
                .get("matrix", &context, backend)
                .unwrap()
                .unwrap()
                .session_id,
            original_selected.session_id
        );
        bridge.shutdown().await.unwrap();
        let restarted = Bridge::new(cfg, BTreeMap::new(), workspace).unwrap();
        restarted
            .handle(event(&format!("/backend {backend}")), &sink)
            .await
            .unwrap();
        restarted.handle(event("/r"), &sink).await.unwrap();
        assert_eq!(
            store.get("matrix", &context, backend).unwrap().unwrap().cwd,
            project.to_string_lossy()
        );
        restarted.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn restored_absolute_paths_resume_the_old_thread_and_backend() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let old = root.join("original-project");
    let relocated = root.join("relocated-copy");
    let workspace = root.join("default-workspace");
    std::fs::create_dir(&old).unwrap();
    std::fs::create_dir(&workspace).unwrap();
    let history = old.join("history.txt");
    std::fs::write(&history, "original native history").unwrap();
    let store_path = root.join("store.json");
    let store = Store::new(&store_path);
    let executable = env!("CARGO_BIN_EXE_acp-fixture");
    let first_audit = root.join("opencode-audit.jsonl");
    let second_audit = root.join("codex-audit.jsonl");
    // A tiny stdio adapter fixture stands in for the native profile. Its
    // session/load reads history from the original project path.
    let cfg = config::load(
        &json!({
            "rateLimitSeconds":0,"sessionStorePath":store_path,
            "matrix":{"respondToAllMessages":true},"sessionPicker":{"enabled":true},
            "acp":{"command":executable,"args":[],"backendId":"old-opencode",
                "env":{"ACP_FIXTURE_RPC_AUDIT":first_audit,
                    "ACP_FIXTURE_HISTORY_FILE":history,"ACP_FIXTURE_PROJECT_DIR":old},
                "backends":{"codex":{"command":executable,"args":[],"backendId":"old-codex",
                    "env":{"ACP_FIXTURE_RPC_AUDIT":second_audit,
                        "ACP_FIXTURE_HISTORY_FILE":history,"ACP_FIXTURE_PROJECT_DIR":old}}}}
        })
        .to_string(),
        &BTreeMap::new(),
    )
    .unwrap();
    let make_bridge = || Bridge::new(cfg.clone(), BTreeMap::new(), workspace.clone()).unwrap();
    let context = make_bridge().context(&event("existing turn"));
    for backend in ["codex", "opencode"] {
        store
            .set(
                soulsteads_messaging::store::Entry {
                    connector: "matrix".into(),
                    thread_id: context.clone(),
                    session_id: "fixture".into(),
                    cwd: old.to_str().unwrap().into(),
                    backend_id: format!("old-{backend}"),
                    updated_at: "2026-01-01T00:00:00Z".into(),
                    backend: backend.into(),
                },
                true,
            )
            .unwrap();
    }
    let original = std::fs::read(&store_path).unwrap();
    std::fs::rename(&old, &relocated).unwrap();
    assert_eq!(store.audit_working_directories().unwrap().issues.len(), 2);
    assert_eq!(std::fs::read(&store_path).unwrap(), original);
    assert!(!old.exists());
    assert!(!first_audit.exists() && !second_audit.exists());

    // Model a mount that puts relocated content back at the exact original
    // path (not a symlink and not a change to the saved cwd or identity).
    std::fs::rename(&relocated, &old).unwrap();
    assert!(store.audit_working_directories().unwrap().issues.is_empty());
    assert_eq!(std::fs::read(&store_path).unwrap(), original);
    let bridge = make_bridge();
    let sink = Recorder::default();
    for input in ["existing turn", "/backend codex", "/p", "/p 1", "/m 1"] {
        bridge.handle(event(input), &sink).await.unwrap();
    }
    for (backend, audit) in [("opencode", first_audit), ("codex", second_audit)] {
        let entry = store.get("matrix", &context, backend).unwrap().unwrap();
        assert_eq!(entry.session_id, "fixture");
        assert_eq!(entry.cwd, old.to_str().unwrap());
        assert_eq!(entry.backend_id, format!("old-{backend}"));
        let calls = rpc(&audit);
        assert!(
            calls.iter().any(|call| call["method"] == "session/load"
                && call["params"]["sessionId"] == "fixture"
                && call["params"]["cwd"] == json!(old)),
            "{calls:?}"
        );
        assert!(!calls.iter().any(|call| call["method"] == "session/new"));
        if backend == "opencode" {
            assert!(calls.iter().any(|call| call["method"] == "session/prompt"
                && call["params"]["sessionId"] == "fixture"));
        }
    }
    assert_eq!(
        store.selected("matrix", &context, "opencode").unwrap(),
        "codex"
    );
    let events = sink.0.lock().await;
    assert!(
        events
            .iter()
            .any(|event| event["text"] == "Backend selected: codex")
    );
    assert!(
        events.iter().any(|event| event["text"]
            .as_str()
            .is_some_and(|text| text.contains("User: original native history"))),
        "{events:?}"
    );
    drop(events);
    bridge.shutdown().await.unwrap();
}
