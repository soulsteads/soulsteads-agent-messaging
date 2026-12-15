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
