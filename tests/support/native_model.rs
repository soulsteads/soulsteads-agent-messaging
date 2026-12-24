use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

pub fn backend(root: &Path) -> Value {
    json!({
        "transport": "native", "command": "/usr/bin/python3",
        "args": ["-B", concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/native_api.py")],
        "agentHome": root,
        "env": {"NATIVE_FIXTURE_ROOT": root, "NATIVE_FIXTURE_MODEL_LIFETIME": "1"}
    })
}

pub async fn disconnect(root: &Path) -> Result<()> {
    std::fs::write(root.join("native-model-stop"), b"")?;
    let stopped = root.join("native-model-exited");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !stopped.is_file() {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .context("owned native fixture did not stop serving")?;
    Ok(())
}

pub fn assert_original_session_unchanged(root: &Path) -> Result<()> {
    let _ = original_pid(root)?;
    let ledger: Value = serde_json::from_slice(&std::fs::read(root.join("native-state.json"))?)?;
    let sessions = ledger["sessions"]
        .as_object()
        .context("native session ledger")?;
    assert_eq!(sessions.len(), 1);
    let session = sessions.values().next().unwrap();
    assert_eq!(session["submissions"], 0);
    assert_eq!(session["info"]["model"]["id"], "fake");
    Ok(())
}

fn original_pid(root: &Path) -> Result<u32> {
    let starts = std::fs::read_to_string(root.join("native-model-starts"))?;
    ensure!(starts.lines().count() == 1, "backend was launched again");
    starts.trim_end().parse().context("native fixture PID")
}

pub fn assert_reaped(root: &Path) -> Result<()> {
    let pid = original_pid(root)?;
    ensure!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "native fixture was not reaped"
    );
    Ok(())
}
