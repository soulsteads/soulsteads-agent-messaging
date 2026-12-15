//! Isolated native transport fixtures for synthetic shell activity.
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
    } else if backend == "codex" {
        json!({"defaultBackend":"codex","backends":{"codex":{
            "command":env!("CARGO_BIN_EXE_codex-acp-rust"),"args":[],
            "env":{"CODEX_PATH":env!("CARGO_BIN_EXE_acp-fixture"),"ACP_CODEX_FIXTURE":"1",
                "CODEX_FIXTURE_AUDIT":root.join("codex-audit.jsonl")}
        }}})
    } else if backend == "claude" {
        json!({"defaultBackend":"claude","backends":{"claude":{
            "command":env!("CARGO_BIN_EXE_claude-acp-rust"),"args":[],
            "env":{"CLAUDE_CODE_EXECUTABLE":env!("CARGO_BIN_EXE_acp-fixture"),
                "CLAUDE_CONFIG_DIR":root.join("claude"),"ACP_CLAUDE_FIXTURE":"1",
                "CLAUDE_FIXTURE_AUDIT":root.join("claude-audit.jsonl")}
        }}})
    } else {
        std::fs::write(root.join("release"), "").unwrap();
        json!({"transport":"native","command":"/usr/bin/python3",
            "args":[concat!(env!("CARGO_MANIFEST_DIR"),"/tests/fixtures/native_api.py")],
            "env":{"NATIVE_FIXTURE_ROOT":root}})
    }
}
