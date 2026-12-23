#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
};

fn record(cwd: &Path) -> Value {
    json!({
        "connector": "matrix", "threadId": "private-thread",
        "sessionId": "private-native-session", "cwd": cwd,
        "backendId": "private-backend", "backend": "opencode",
        "updatedAt": "2026-01-01T00:00:00Z"
    })
}

#[test]
fn audit_legacy_and_manifest_stores_without_starting_or_mutating_anything() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let state = root.join("state");
    let agent = state.join("worker");
    fs::create_dir_all(&agent).unwrap();
    for path in [&state, &agent] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let original = root.join("private-original-path");
    let missing = root.join("private-missing-path");
    let nondir = root.join("private-file");
    let alias = root.join("private-alias");
    let blocked = root.join("private-denied");
    fs::create_dir(&original).unwrap();
    fs::write(&nondir, "").unwrap();
    symlink(&original, &alias).unwrap();
    fs::create_dir(&blocked).unwrap();
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).unwrap();
    // SAFETY: geteuid has no preconditions and does not alter the process.
    let non_root = unsafe { libc::geteuid() } != 0;

    let config = root.join("bridge.json");
    let store = root.join("store.json");
    let manifest_store = agent.join("sessions.json");
    // The gateway validates the bot ID and token separator even in audit mode.
    let telegram = json!({"enabled": true, "token": "123:fixture-only",
        "allowedUsers": ["fixture-owner"]});
    let invoke = |flag| {
        Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
            .current_dir(&root)
            .env_clear()
            .args([flag, "--config"])
            .arg(&config)
            .output()
            .unwrap()
    };

    for (config_body, store_path) in [
        (json!({"sessionStorePath":store,"telegram":telegram}), &store),
        (
            json!({"stateDir":state,"agents":[{"id":"worker","config":{"telegram":telegram}}]}),
            &manifest_store,
        ),
    ] {
        fs::write(&config, config_body.to_string()).unwrap();
        let output = invoke("--check-session-paths");
        assert!(output.status.success());
        assert!(!store_path.exists());

        let entries = [
            record(&original),
            record(&missing),
            record(&nondir),
            record(&alias),
            record(Path::new("relative")),
            record(&blocked),
        ];
        let input = json!({"version":2,"sessions":entries,"selectedBackends":[
            {"connector":"matrix","threadId":"private-thread","backend":"opencode"}
        ]})
        .to_string();
        fs::write(store_path, &input).unwrap();
        assert!(
            invoke("--check-config").status.success(),
            "ordinary config check should not audit"
        );
        let failure = invoke("--check-session-paths");
        assert_eq!(failure.status.code(), Some(1));
        let error = String::from_utf8(failure.stderr).unwrap();
        for diagnostic in [
            "sessions[1].cwd: directory is missing",
            "sessions[2].cwd: path is not a directory",
            "sessions[3].cwd: resolved path differs",
            "sessions[4].cwd: path is not absolute",
        ] {
            assert!(error.contains(diagnostic), "{error}");
        }
        if non_root {
            assert!(
                error.contains("sessions[5].cwd: directory cannot be accessed"),
                "{error}"
            );
        }
        assert!(!error.contains("private-"), "{error}");
        assert_eq!(fs::read_to_string(store_path).unwrap(), input);
        assert!(!missing.exists());

        fs::write(store_path, br#"{"unexpected":"private-empty"}"#).unwrap();
        let malformed = invoke("--check-session-paths");
        assert_eq!(malformed.status.code(), Some(1));
        let error = String::from_utf8(malformed.stderr).unwrap();
        assert!(error.contains("saved session store could not be read or validated"));
        assert!(!error.contains("private-"));

        let only_valid =
            json!({"version":2,"sessions":[record(&original)], "selectedBackends":[]}).to_string();
        fs::write(store_path, &only_valid).unwrap();
        let success = invoke("--check-session-paths");
        assert!(
            success.status.success(),
            "{}",
            String::from_utf8_lossy(&success.stderr)
        );
        assert!(String::from_utf8_lossy(&success.stdout).contains("1 saved session(s) checked; 0"));
        assert_eq!(fs::read_to_string(store_path).unwrap(), only_valid);
    }
    assert_eq!(fs::read_dir(&agent).unwrap().count(), 1);
}

#[test]
fn private_workspace_audit_requires_the_normal_store_permissions() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let state = root.join("state");
    let agent = state.join("worker");
    let workspace = root.join("workspace");
    for path in [&root, &state, &agent, &workspace] {
        if path != &root {
            fs::create_dir(path).unwrap();
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let config = root.join("gateway.json");
    fs::write(
        &config,
        json!({
            "stateDir": state,
            "privateWorkspace": {
                "directory": workspace, "owner": "fixture-owner",
                "origin": "https://workspace.example.org", "agents": ["worker"]
            },
            "agents": [{"id": "worker", "config": {}}],
        })
        .to_string(),
    )
    .unwrap();
    let store = agent.join("sessions.json");
    let contents =
        json!({"version": 2, "sessions": [record(&root)], "selectedBackends": []}).to_string();
    fs::write(&store, &contents).unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
            .current_dir(&root)
            .env_clear()
            .args(["--check-session-paths", "--config"])
            .arg(&config)
            .output()
            .unwrap()
    };
    fs::set_permissions(&store, fs::Permissions::from_mode(0o644)).unwrap();
    let refused = run();
    assert_eq!(refused.status.code(), Some(1));
    let stderr = String::from_utf8(refused.stderr).unwrap();
    assert!(
        stderr.contains("saved session store could not be read or validated"),
        "{stderr}"
    );
    assert!(!stderr.contains("private-native-session"), "{stderr}");
    fs::set_permissions(&store, fs::Permissions::from_mode(0o600)).unwrap();
    let passed = run();
    assert!(
        passed.status.success(),
        "{}",
        String::from_utf8_lossy(&passed.stderr)
    );
    assert!(String::from_utf8_lossy(&passed.stdout).contains("1 saved session(s) checked; 0"));
    assert_eq!(fs::read_to_string(store).unwrap(), contents);
    assert_eq!(fs::read_dir(agent).unwrap().count(), 1);
    assert_eq!(fs::read_dir(workspace).unwrap().count(), 0);
}
