use serde_json::json;
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[test]
fn positional_exit_status_reports_a_rejected_turn_without_changing_interactive_exit() {
    let empty = json!({"stopReason": "end_turn"});
    let usable = json!({"stopReason": "end_turn", "text": "reply marker"});
    for (script, expected, interactive) in [
        (vec![empty.clone(), empty.clone()], 1, false),
        (vec![usable.clone()], 0, false),
        (vec![empty.clone(), usable], 0, false),
        (vec![empty], 0, true),
    ] {
        let root = tempfile::tempdir().unwrap();
        let script_path = root.path().join("script.json");
        let config = root.path().join("config.json");
        let count = root.path().join("counter");
        let expected_prompts = script.len();
        std::fs::write(&script_path, json!(script).to_string()).unwrap();
        std::fs::write(
            &config,
            json!({
                "rateLimitSeconds": 0,
                "sessionStorePath": root.path().join("store.json"),
                "acp": {
                    "command": env!("CARGO_BIN_EXE_acp-fixture"), "args": [],
                    "env": {
                        "ACP_FIXTURE_MATRIX_SCRIPT": script_path,
                        "ACP_FIXTURE_MATRIX_COUNTER": count,
                    }
                }
            })
            .to_string(),
        )
        .unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"));
        command
            .current_dir(root.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", root.path())
            .env("SESSION_BASE_DIR", root.path().join("sessions"))
            .arg("--config")
            .arg(&config)
            .arg("--no-images");
        let result = if interactive {
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(b"query\n/quit\n")
                .unwrap();
            child.wait_with_output().unwrap()
        } else {
            command.arg("query").output().unwrap()
        };
        let out = String::from_utf8_lossy(&result.stdout);
        let err = String::from_utf8_lossy(&result.stderr);
        assert_eq!(
            result.status.code(),
            Some(expected),
            "stdout={out:?}, stderr={err:?}"
        );
        assert_eq!(
            std::fs::read_to_string(count).unwrap().trim(),
            expected_prompts.to_string()
        );
        if expected == 1 {
            assert!(out.is_empty(), "{out}");
            assert!(
                err.contains("completed without returning a usable response"),
                "{err}"
            );
            assert!(!err.contains("verify local configuration"), "{err}");
        } else if !interactive {
            assert!(out.contains("reply marker"), "{out}");
            assert!(err.is_empty(), "{err}");
        }
    }
}
