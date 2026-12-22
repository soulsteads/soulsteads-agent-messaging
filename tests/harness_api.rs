use async_trait::async_trait;
use serde_json::{Value, json};
use soulsteads_messaging::{
    config,
    runtime::{Bridge, Event, Sink},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::mpsc,
    time::{sleep, timeout},
};

struct Server {
    bridge: Arc<Bridge>,
    compact_release: PathBuf,
}

#[derive(Clone, Copy)]
enum Backend {
    Codex,
    Claude,
    Pi,
    OpenCode,
}

impl Backend {
    fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Pi => "pi",
            Self::OpenCode => "opencode",
        }
    }

    fn audit_file(self) -> &'static str {
        match self {
            Self::OpenCode => "rpc.jsonl",
            Self::Codex | Self::Claude | Self::Pi => "native.jsonl",
        }
    }

    fn configuration(
        self,
        root: &Path,
        audit: &Path,
        marker: &Path,
        compact_release: &Path,
        compact_failure: bool,
    ) -> Value {
        match self {
            Self::Codex => json!({
                "command": env!("CARGO_BIN_EXE_codex-acp-rust"),
                "args": [],
                "env": {
                    "CODEX_PATH": env!("CARGO_BIN_EXE_acp-fixture"),
                    "ACP_CODEX_FIXTURE": "1",
                    "CODEX_FIXTURE_AUDIT": audit,
                    "CODEX_FIXTURE_COMPACT_MARKER": marker,
                    "CODEX_FIXTURE_COMPACT_RELEASE": compact_release,
                    "CODEX_FIXTURE_COMPACT_FAILURE": compact_failure.to_string(),
                }
            }),
            Self::Claude => json!({
                "command": env!("CARGO_BIN_EXE_claude-acp-rust"),
                "args": [],
                "env": {
                    "CLAUDE_CODE_EXECUTABLE": env!("CARGO_BIN_EXE_acp-fixture"),
                    "CLAUDE_CONFIG_DIR": root.join("config"),
                    "ACP_CLAUDE_FIXTURE": "1",
                    "CLAUDE_FIXTURE_AUDIT": audit,
                }
            }),
            Self::Pi => json!({
                "command": env!("CARGO_BIN_EXE_pi-acp-rust"),
                "args": [],
                "env": {
                    "PI_PATH": env!("CARGO_BIN_EXE_acp-fixture"),
                    "ACP_PI_FIXTURE": "1",
                    "PI_CODING_AGENT_DIR": root.join("agent"),
                    "PI_FIXTURE_AUDIT": audit,
                }
            }),
            Self::OpenCode => json!({
                "command": env!("CARGO_BIN_EXE_opencode-acp-rust"),
                "args": [],
                "env": {
                    "OPENCODE_PATH": env!("CARGO_BIN_EXE_acp-fixture"),
                    "ACP_FIXTURE_RPC_AUDIT": audit,
                }
            }),
        }
    }

    fn native_prompt_count(self, requests: &[Value]) -> usize {
        requests
            .iter()
            .filter(|request| match self {
                Self::Codex => request["method"] == "turn/start",
                Self::Claude => request["type"] == "user",
                Self::Pi => request["type"] == "prompt",
                Self::OpenCode => request["method"] == "session/prompt",
            })
            .count()
    }
}

impl Server {
    async fn start(root: &Path, compact_failure: bool, backend: Backend) -> Self {
        let audit = root.join(backend.audit_file());
        let marker = root.join("compact.marker");
        let compact_release = root.join("compact.release");
        let mut backends = serde_json::Map::new();
        backends.insert(
            backend.name().to_owned(),
            backend.configuration(root, &audit, &marker, &compact_release, compact_failure),
        );
        let mut settings = json!({
            "rateLimitSeconds": 0,
            "sessionStorePath": root.join("store.json"),
            "acp": {
                "defaultBackend": backend.name(),
                "timeoutMs": 3000,
                "backends": backends
            },
            "telegram": {"enabled": false}, "matrix": {"enabled": false}, "mattermost": {"enabled": false},
            "slack": {"enabled": false}, "discord": {"enabled": false}, "whatsapp": {"enabled": false}
        });
        if matches!(backend, Backend::OpenCode) {
            let specification =
                backend.configuration(root, &audit, &marker, &compact_release, compact_failure);
            settings["acp"]
                .as_object_mut()
                .unwrap()
                .extend(specification.as_object().unwrap().clone());
        }
        let home = root.join("home");
        let tmp = root.join("tmp");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&tmp).unwrap();
        let env = std::collections::BTreeMap::from([
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("HOME".into(), home.to_string_lossy().into_owned()),
            ("TMPDIR".into(), tmp.to_string_lossy().into_owned()),
        ]);
        let config = config::load(&settings.to_string(), &env).unwrap();
        Self {
            bridge: Arc::new(Bridge::new(config, env, root.join("sessions")).unwrap()),
            compact_release,
        }
    }

    async fn stop(self) {
        self.bridge.shutdown().await.unwrap();
    }
}

struct Recorder(mpsc::UnboundedSender<Value>);

#[async_trait]
impl Sink for Recorder {
    async fn emit(&self, event: Value) -> anyhow::Result<()> {
        self.0.send(event).map_err(anyhow::Error::from)
    }

    fn preserve_established_web_session(&self) -> bool {
        true
    }
}

fn start_prompt(server: &Server, text: &str) -> mpsc::UnboundedReceiver<Value> {
    let (tx, rx) = mpsc::unbounded_channel();
    let event = Event::web("compact-contract", text);
    let bridge = server.bridge.clone();
    tokio::spawn(async move {
        let _ = bridge.handle_web(event, &Recorder(tx)).await;
    });
    rx
}

async fn prompt(server: &Server, text: &str) -> Vec<Value> {
    collect_until_done(&mut start_prompt(server, text)).await
}

async fn collect_until_done(rx: &mut mpsc::UnboundedReceiver<Value>) -> Vec<Value> {
    timeout(Duration::from_secs(5), async {
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            let done = event["type"] == "done";
            events.push(event);
            if done {
                return events;
            }
        }
        panic!("bridge turn ended without done: {events:?}")
    })
    .await
    .unwrap()
}

async fn wait_for_file(path: &Path) {
    timeout(Duration::from_secs(5), async {
        while !path.is_file() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

fn audit(root: &Path, backend: Backend) -> Vec<Value> {
    std::fs::read_to_string(root.join(backend.audit_file()))
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn visible(events: &[Value]) -> String {
    let chunks = events
        .iter()
        .filter(|event| event["type"] == "chunk")
        .filter_map(|event| event["text"].as_str())
        .collect::<String>();
    events
        .iter()
        .filter(|event| {
            matches!(event["type"].as_str(), Some("chunk" | "response" | "notice"))
                && !(event["type"] == "response" && event["text"] == chunks)
        })
        .filter_map(|event| event["text"].as_str())
        .collect()
}

fn assert_prompt_terminal_order(events: &[Value]) {
    let output = events
        .iter()
        .position(|event| {
            matches!(
                event["type"].as_str(),
                Some("chunk" | "response" | "notice")
            )
        })
        .unwrap();
    let prompt_end = events
        .iter()
        .position(|event| event["type"] == "prompt_end")
        .unwrap();
    let done = events
        .iter()
        .position(|event| event["type"] == "done")
        .unwrap();
    assert!(output < prompt_end && prompt_end < done, "{events:?}");
}

#[tokio::test]
async fn compiled_adapter_bridge_codex_compact_acknowledges_only_after_native_terminal_and_recovers() {
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(root.path(), false, Backend::Codex).await;
    let setup = prompt(&server, "hello").await;
    assert_eq!(visible(&setup), "native reply", "{setup:?}");
    let mut rx = start_prompt(&server, "/compact");
    wait_for_file(&root.path().join("compact.marker")).await;
    let mut before_release = vec![];
    while let Ok(Some(event)) = timeout(Duration::from_millis(100), rx.recv()).await {
        before_release.push(event);
    }
    assert!(
        before_release.iter().all(|event: &Value| {
            !matches!(event["type"].as_str(), Some("prompt_end" | "done"))
                && !event["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("Context compacted"))
        }),
        "native terminal is held; acknowledgement must not arrive early: {before_release:?}"
    );
    std::fs::write(&server.compact_release, "release").unwrap();
    let mut compact = before_release;
    compact.extend(collect_until_done(&mut rx).await);
    assert_eq!(visible(&compact), "Context compacted", "{compact:?}");
    assert_eq!(
        compact
            .iter()
            .filter(|event| event["type"] == "prompt_end")
            .count(),
        1,
        "{compact:?}"
    );
    assert!(
        compact.iter().all(|event| event["type"] != "error"),
        "{compact:?}"
    );
    assert!(
        compact
            .iter()
            .all(|event| event["type"] != "session_state" || event["state"] != "stale-invalidated"),
        "{compact:?}"
    );
    assert!(!visible(&compact).contains("Sorry,"), "{compact:?}");
    assert_eq!(
        std::fs::read_to_string(root.path().join("compact.marker")).unwrap(),
        "item completed; turn still active"
    );
    let native = audit(root.path(), Backend::Codex);
    assert_eq!(
        native
            .iter()
            .filter(|request| request["method"] == "thread/compact/start")
            .count(),
        1,
        "{native:?}"
    );
    assert_eq!(
        native
            .iter()
            .filter(|request| request["method"] == "turn/start")
            .count(),
        1,
        "{native:?}"
    );

    let followup = prompt(&server, "hello").await;
    assert_eq!(visible(&followup), "native reply", "{followup:?}");
    assert!(
        followup.iter().all(|event| event["type"] != "error"),
        "{followup:?}"
    );
    let native = audit(root.path(), Backend::Codex);
    assert_eq!(
        native
            .iter()
            .filter(|request| request["method"] == "turn/start")
            .count(),
        2,
        "{native:?}"
    );
    server.stop().await;
}

#[tokio::test]
async fn compiled_adapter_bridge_codex_compact_failure_has_no_ack_and_ordinary_empty_prompt_still_errors()
{
    let root = tempfile::tempdir().unwrap();
    let server = Server::start(root.path(), true, Backend::Codex).await;
    let setup = prompt(&server, "hello").await;
    assert_eq!(visible(&setup), "native reply", "{setup:?}");
    let compact = prompt(&server, "/compact").await;
    assert!(
        compact.iter().any(|event| event["type"] == "error"),
        "{compact:?}"
    );
    assert!(
        !visible(&compact).contains("Context compacted"),
        "{compact:?}"
    );
    assert!(!visible(&compact).contains("Sorry,"), "{compact:?}");

    let empty = prompt(&server, "empty").await;
    assert!(
        empty.iter().any(|event| {
            event["type"] == "error"
                && event["message"]
                    == "The agent returned no usable reply. Your current session was kept; the message was not resent."
        }),
        "{empty:?}"
    );
    assert!(visible(&empty).is_empty(), "{empty:?}");
    assert!(
        empty
            .iter()
            .all(|event| event["type"] != "session_state" || event["state"] != "stale-invalidated"),
        "{empty:?}"
    );
    let native = audit(root.path(), Backend::Codex);
    assert_eq!(
        native
            .iter()
            .filter(|request| request["method"] == "thread/compact/start")
            .count(),
        1,
        "{native:?}"
    );
    let turns_before_followup: Vec<_> = native
        .iter()
        .filter(|request| request["method"] == "turn/start")
        .collect();
    assert_eq!(turns_before_followup.len(), 2, "{native:?}");
    let thread_id = turns_before_followup[0]["params"]["threadId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .expect("initial Codex thread");
    assert_eq!(turns_before_followup[1]["params"]["threadId"], thread_id);

    let followup = prompt(&server, "hello").await;
    assert_eq!(visible(&followup), "native reply", "{followup:?}");
    let after = audit(root.path(), Backend::Codex);
    let turns_after_followup: Vec<_> = after
        .iter()
        .filter(|request| request["method"] == "turn/start")
        .collect();
    assert_eq!(turns_after_followup.len(), 3, "{after:?}");
    assert_eq!(turns_after_followup[2]["params"]["threadId"], thread_id);
    assert_eq!(
        after
            .iter()
            .filter(|request| request["method"] == "thread/start")
            .count(),
        1,
        "{after:?}"
    );
    assert!(
        native
            .iter()
            .all(|request| request["method"] != "turn/steer"),
        "{native:?}"
    );
    server.stop().await;
}

#[tokio::test]
async fn compiled_adapter_bridge_native_adapter_basics_cover_prompt_and_local_commands() {
    for (backend, expected_reply) in [
        (Backend::Claude, Some("native reply")),
        (Backend::Pi, Some("native reply")),
        (Backend::OpenCode, Some("hello world")),
    ] {
        let root = tempfile::tempdir().unwrap();
        let server = Server::start(root.path(), false, backend).await;

        let reply = prompt(&server, "hello").await;
        assert!(!visible(&reply).is_empty(), "{}: {reply:?}", backend.name());
        if let Some(expected_reply) = expected_reply {
            assert_eq!(
                visible(&reply),
                expected_reply,
                "{}: {reply:?}",
                backend.name()
            );
        }
        assert_prompt_terminal_order(&reply);

        let status = prompt(&server, "/status").await;
        assert!(
            visible(&status).contains("Messages: 1"),
            "{}: {status:?}",
            backend.name()
        );
        let help = prompt(&server, "/help").await;
        assert!(
            visible(&help).contains("Bridge commands:"),
            "{}: {help:?}",
            backend.name()
        );
        let clear = prompt(&server, "/clear").await;
        assert!(
            visible(&clear).contains("Session cleared. Next message will start a fresh session."),
            "{}: {clear:?}",
            backend.name()
        );
        assert!(
            clear
                .iter()
                .any(|event| event["type"] == "session_state" && event["state"] == "cleared"),
            "{}: {clear:?}",
            backend.name()
        );
        assert_eq!(
            backend.native_prompt_count(&audit(root.path(), backend)),
            1,
            "{}: local commands must not submit native prompts",
            backend.name()
        );
        for events in [&reply, &status, &help, &clear] {
            assert!(
                events.iter().all(|event| event["type"] != "error"),
                "{}: {events:?}",
                backend.name()
            );
            assert!(
                !visible(events).contains("Sorry,"),
                "{}: {events:?}",
                backend.name()
            );
        }

        server.stop().await;
    }
}
