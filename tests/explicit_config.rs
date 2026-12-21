use std::process::Command;

#[test]
fn explicit_invalid_config_fails_closed_without_disclosing_content() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("required.json");
    for content in [None, Some("{\"private_fixture_marker\":")] {
        if let Some(content) = content {
            std::fs::write(&path, content).unwrap();
        }
        let output = Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
            .current_dir(root.path())
            .args(["--check-config", "--config"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "explicit invalid config was accepted"
        );
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private_fixture_marker"));
        assert!(!String::from_utf8_lossy(&output.stdout).contains("loaded successfully"));
    }
    std::fs::write(&path, "{}").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
        .current_dir(root.path())
        .args(["--check-config", "--config"])
        .arg(&path)
        .output()
        .unwrap();
    assert!(output.status.success(), "valid explicit config refused");
}

#[test]
fn implicit_missing_config_retains_default_startup_contract() {
    let root = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
        .current_dir(root.path())
        .arg("--check-config")
        .output()
        .unwrap();
    assert!(output.status.success());
}

#[test]
fn discord_preflight_and_startup_use_only_the_effective_env_token() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("bridge.json");
    let check = |mode: &str, token: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"));
        command
            .current_dir(root.path())
            .env_clear()
            .env("HOME", root.path())
            .args([mode, "--config"])
            .arg(&path);
        if let Some(token) = token {
            command.env("DISCORD_BOT_TOKEN", token);
        }
        command.output().unwrap()
    };
    std::fs::write(
        &path,
        r#"{"discord":{"enabled":true,"allowedUsers":["123"],"token":"config-only-fixture"}}"#,
    )
    .unwrap();
    for mode in ["--check-config", "--serve"] {
        for token in [None, Some("  ")] {
            let output = check(mode, token);
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(1), "{mode}: {stderr}");
            assert!(stderr.contains("Discord connector requires DISCORD_BOT_TOKEN"));
            assert!(!stderr.contains("config-only-fixture"));
        }
    }
    let output = check("--check-config", Some("env-token-fixture"));
    assert!(output.status.success(), "{:?}", output);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("env-token-fixture"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("env-token-fixture"));

    let dotenv = root.path().join(".env");
    std::fs::write(&dotenv, "DISCORD_BOT_TOKEN=project-token-fixture\n").unwrap();
    let output = check("--check-config", None);
    assert!(output.status.success(), "{:?}", output);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("project-token-fixture"));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("project-token-fixture"));
    std::fs::remove_file(dotenv).unwrap();

    std::fs::write(
        &path,
        r#"{"telegram":{"enabled":true,"allowedUsers":["1"],"token":"1:telegram-fixture"}}"#,
    )
    .unwrap();
    assert!(check("--check-config", None).status.success());
}

fn config_check(root: &std::path::Path, config: Option<&str>) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"));
    command
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .arg("--check-config");
    if let Some(config) = config {
        command.args(["--config", config]);
    }
    command.output().unwrap()
}

#[test]
fn config_check_rejects_malformed_discovered_file_without_echoing_values() {
    let root = tempfile::tempdir().unwrap();
    let filename = "soulsteads-messaging.json";
    let path = root.path().join(filename);
    for content in [
        r#"{"botName":"private_fixture_marker",}"#,
        r#"["private_fixture_marker"]"#,
    ] {
        std::fs::write(&path, content).unwrap();
        for config in [None, Some(filename)] {
            let output = config_check(root.path(), config);
            let stderr = String::from_utf8(output.stderr).unwrap();
            assert_eq!(output.status.code(), Some(1));
            assert!(output.stdout.is_empty());
            assert!(stderr.contains("valid JSON object"), "{stderr}");
            assert!(!stderr.contains("private_fixture_marker"), "{stderr}");
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
    }
    std::fs::write(&path, r#"{"botName":"private_fixture_marker"}"#).unwrap();
    assert!(config_check(root.path(), None).status.success());
    std::fs::remove_file(path).unwrap();
    assert!(config_check(root.path(), None).status.success());
    assert!(!config_check(root.path(), Some(filename)).status.success());
}

#[test]
fn config_check_names_missing_agent_network_feature() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("soulsteads-messaging.json");
    let mut config = serde_json::json!({
        "agentMessaging": {
            "enabled": true,
            "tools": {"enabled": true, "harness": "codex"},
            "agents": []
        }
    });
    std::fs::write(&path, config.to_string()).unwrap();
    let output = config_check(root.path(), Some("soulsteads-messaging.json"));
    if cfg!(feature = "agent-network") {
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    } else {
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(stderr.contains("agent-network build feature"), "{stderr}");
        assert!(
            stderr.contains("agentMessaging.tools.enabled to false"),
            "{stderr}"
        );
        assert!(!stderr.contains("Chat bridge failed"), "{stderr}");
    }
    config["agentMessaging"]["tools"]["enabled"] = false.into();
    std::fs::write(&path, config.to_string()).unwrap();
    assert!(config_check(root.path(), None).status.success());
}
