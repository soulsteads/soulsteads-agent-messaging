//! Isolated Pi RPC and native OpenCode transports for synthetic chat activity.
use serde_json::{Value, json};
use std::path::Path;

pub const PROMPT: &str = "chat-shell-activity";

pub fn acp(root: &Path, backend: &str) -> Value {
    if backend == "pi" {
        json!({"defaultBackend":"pi","backends":{"pi":{
            "command":env!("CARGO_BIN_EXE_pi-acp-rust"),"args":[],
            "env":{"PI_PATH":env!("CARGO_BIN_EXE_acp-fixture"),
                "ACP_PI_FIXTURE":"1","PI_CODING_AGENT_DIR":root.join("pi"), "PI_FIXTURE_AUDIT":root.join("pi-audit.jsonl")}
        }}})
    } else {
        std::fs::write(root.join("release"), "").unwrap();
        json!({"transport":"native","command":"/usr/bin/python3",
            "args":[concat!(env!("CARGO_MANIFEST_DIR"),"/tests/fixtures/native_api.py")],
            "env":{"NATIVE_FIXTURE_ROOT":root}})
    }
}
