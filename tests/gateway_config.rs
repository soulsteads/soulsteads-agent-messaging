#![cfg(unix)]

use serde_json::{Value, json};
use soulsteads_messaging::gateway::Gateway;
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::Path,
    process::Command,
    time::Duration,
};

fn private_directory(path: &Path) {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn reviewed_home_requires_exact_owner_dedicated_state_and_builtin_codex() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    for name in [
        "state",
        "state/research",
        "workspace",
        "project",
        "native-session",
    ] {
        private_directory(&root.join(name));
    }
    let environment = BTreeMap::from([("HOME".into(), root.join("ambient").display().to_string())]);
    let manifest = json!({
        "stateDir": root.join("state"),
        "privateWorkspace": {"directory":root.join("workspace"),"owner":"fixture-owner",
            "origin":"https://workspace.example.org","agents":["research"]},
        "agents": [{"id":"research","config":{"acp":{"defaultBackend":"codex","agentHome":root.join("project")}},
            "homeLink":{"owner":"fixture-owner","executable":root.join("uninstalled-home"),"source":root.join("hermes"),
                "name":"reviewer","profile":"default","codexHome":root.join("native-session"),"label":"Reviewer",
                "accountLabel":"Approved Codex", "model":"fixture-model", "reviewId":"a".repeat(64)}}],
    });
    Gateway::load(manifest.clone(), &environment).unwrap_or_else(|error| panic!("{error:#}"));
    for (pointer, value) in [
        ("/agents/0/homeLink/owner", json!("different-owner")),
        (
            "/agents/0/homeLink/codexHome",
            json!(root.join("ambient/.codex")),
        ),
        (
            "/agents/0/homeLink/executable",
            json!(root.join("project/home")),
        ),
        ("/agents/0/config/acp/defaultBackend", json!("opencode")),
        ("/agents/0/config/web", json!({"enabled":true})),
    ] {
        let mut changed = manifest.clone();
        let (parent, property) = pointer.rsplit_once('/').unwrap();
        changed.pointer_mut(parent).unwrap()[property] = value;
        assert!(
            Gateway::load(changed, &environment).is_err(),
            "admitted {pointer}"
        );
    }
}

#[tokio::test]
async fn serve_fails_with_a_token_diagnostic_when_only_slack_is_enabled() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("bridge.json");
    fs::write(
        &path,
        json!({"slack":{"enabled":true,"allowedUsers":["U_FIXTURE"]}}).to_string(),
    )
    .unwrap();
    for (missing, configured, blank) in [
        ("SLACK_APP_TOKEN", "SLACK_BOT_TOKEN", false),
        ("SLACK_BOT_TOKEN", "SLACK_APP_TOKEN", true),
    ] {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"));
        command
            .current_dir(root.path())
            .env_clear()
            .env(configured, "fixture-slack-token")
            .args(["--serve", "--config"])
            .arg(&path)
            .kill_on_drop(true);
        if blank {
            command.env(missing, "  ");
        }
        let output = tokio::time::timeout(Duration::from_secs(10), command.output())
            .await
            .expect("Slack-only startup did not exit")
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains(&format!(
                "Slack connector not started: {missing} is missing"
            )),
            "missing Slack credential diagnostic: {stderr}"
        );
        assert!(!stderr.contains("fixture-slack-token"));
    }
}

#[test]
fn check_config_validates_agent_bindings_without_opening_state_or_connecting() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().canonicalize().unwrap().join("state");
    private_directory(&state);
    private_directory(&state.join("research"));
    private_directory(&state.join("build"));
    let path = root.path().join("gateway.json");
    let check = |supplied: &str| {
        fs::write(&path, supplied).unwrap();
        Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
            .current_dir(root.path())
            .env_clear()
            .env("RESEARCH_BOT", "101:fixture-research")
            .env("BUILD_BOT", "102:fixture-build")
            .env("TELEGRAM_BOT_TOKEN", "103:must-not-override")
            .env("TELEGRAM_ALLOWED_USERS", "999")
            .args(["--check-config", "--config"])
            .arg(&path)
            .output()
            .unwrap()
    };
    let base = json!({"stateDir":state,"agents":[
        {"id":"research","config":{"telegram":{"enabled":true,"token":"{env:RESEARCH_BOT}","allowedUsers":["1"]}}},
        {"id":"build","config":{"telegram":{"enabled":true,"token":"{env:BUILD_BOT}","allowedUsers":["2"]}}}
    ]});
    let result = check(&base.to_string());
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let invalid: &[(&str, Value, &str)] = &[
        ("/agents", json!([]), "agents"),
        (
            "/agents/1/config",
            json!({"acp": []}),
            "acp must be an object",
        ),
        ("/agents/1/id", json!("research"), "Duplicate agent ID"),
        ("/agents/1/id", json!("../build"), "agent ID"),
        (
            "/agents/1/config/telegram/token",
            json!("101:fixture-rotated"),
            "Duplicate Telegram bot",
        ),
        (
            "/agents/1/config/telegram/token",
            json!("{env:UNSET_BOT}"),
            "telegram.token",
        ),
        (
            "/agents/1/config/telegram/allowedUsers",
            json!([]),
            "allowedUsers",
        ),
        (
            "/agents/1/config/telegram/enabled",
            json!(false),
            "No connectors enabled",
        ),
        (
            "/agents/1/config/telegram/enabled",
            json!("true"),
            "enabled must be a boolean",
        ),
    ];
    for (pointer, replacement, diagnostic) in invalid {
        let mut supplied = base.clone();
        *supplied.pointer_mut(pointer).unwrap() = replacement.clone();
        let result = check(&supplied.to_string());
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "invalid {pointer} was accepted");
        assert!(
            stderr.contains(diagnostic),
            "unexpected diagnostic: {stderr}"
        );
        assert!(!stderr.contains("fixture-") && result.stdout.is_empty());
    }
    let duplicate = base.to_string().replacen(
        "\"id\":\"build\"",
        "\"id\":\"research\",\"id\":\"build\"",
        1,
    );
    assert!(!check(&duplicate).status.success());
    assert_eq!(fs::read_dir(state.join("research")).unwrap().count(), 0);
    assert_eq!(fs::read_dir(state.join("build")).unwrap().count(), 0);
}

#[test]
fn gateway_socket_connectors_share_the_workspace_with_independent_credentials() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let state = root.join("state");
    private_directory(&state);
    private_directory(&state.join("research"));
    private_directory(&state.join("build"));
    private_directory(&root.join("workspace"));
    let env = BTreeMap::from([
        ("RESEARCH_SLACK_BOT".into(), "xoxb-fixture-research".into()),
        ("RESEARCH_SLACK_APP".into(), "xapp-fixture-research".into()),
        (
            "RESEARCH_DISCORD_BOT".into(),
            "fixture-research-discord".into(),
        ),
        ("SLACK_BOT_TOKEN".into(), "fixture-unscoped".into()),
        ("DISCORD_BOT_TOKEN".into(), "fixture-unscoped".into()),
    ]);
    let manifest = json!({
        "stateDir":state,
        "agents":[{"id":"research","config":{}}],
        "privateWorkspace":{
            "directory":root.join("workspace"),"owner":"fixture-owner",
            "origin":"http://127.0.0.1:38201","browserLogin":true,"agents":["research"],
        },
    });
    let slack = json!({"enabled":true,"allowedUsers":["U123"],"botToken":"{env:RESEARCH_SLACK_BOT}","appToken":"{env:RESEARCH_SLACK_APP}"});
    let discord =
        json!({"enabled":true,"allowedUsers":["123"],"botToken":"{env:RESEARCH_DISCORD_BOT}"});
    let cases = [
        json!({"slack":slack}),
        json!({"discord":discord}),
        json!({"slack":slack,"discord":discord}),
    ];
    for config in cases {
        let mut input = manifest.clone();
        input["agents"][0]["config"] = config.clone();
        let checked = Gateway::load(input, &env).unwrap();
        assert!(
            checked
                .workspace
                .as_ref()
                .is_some_and(|ws| ws.includes("research"))
        );
        let checked = &checked.agents[0].config;
        assert_ne!(
            checked["web"]["enabled"], true,
            "No legacy Web listener needed"
        );
        if config["slack"]["enabled"] == true {
            assert_eq!(checked["slack"]["botToken"], "xoxb-fixture-research");
        }
        if config["discord"]["enabled"] == true {
            assert_eq!(checked["discord"]["botToken"], "fixture-research-discord");
        }
    }
    let mut invalid = manifest.clone();
    invalid["agents"][0]["config"]["slack"] = json!({"enabled":true,"allowedUsers":["U123"]});
    let error = Gateway::load(invalid, &env).err().unwrap().to_string();
    assert!(error.contains("slack.botToken"));
    assert!(!error.contains("fixture-unscoped"));

    for connector in ["slack", "discord"] {
        let mut duplicate = manifest.clone();
        let both = json!({"slack":slack,"discord":discord});
        duplicate["agents"] = json!([
            {"id":"research","config":{(connector):both[connector]}},
            {"id":"build","config":{(connector):both[connector]}},
        ]);
        let error = Gateway::load(duplicate, &env).err().unwrap().to_string();
        assert!(error.contains(&format!("Duplicate {connector}.botToken")));
        assert!(!error.contains("fixture-research"));
    }
}

#[tokio::test]
async fn all_five_gateway_bindings_and_workspace_validate_offline_without_secret_output() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let state = root.join("state");
    let workspace = root.join("workspace");
    private_directory(&state);
    private_directory(&state.join("research"));
    private_directory(&workspace);
    let issued = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
            .current_dir(&root)
            .env_clear()
            .args(["workspace", "issue-key", "--directory"])
            .arg(&workspace)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("fixture key issuance timed out")
    .unwrap();
    assert!(issued.status.success(), "fixture key issuance failed");
    let key = |directory: &Path| {
        fs::read_dir(directory)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), fs::read(entry.path()).unwrap())
            })
            .collect::<BTreeMap<_, _>>()
    };
    let before = key(&workspace);
    let mut manifest = json!({
        "stateDir": state,
        "privateWorkspace": {
            "directory": workspace, "owner":"fixture-owner",
            "origin":"http://127.0.0.1:38201", "browserLogin":true,
            "agents":["research"],
        },
        "agents":[{"id":"research","config":{
            "telegram":{"enabled":true,"token":"{env:FIXTURE_TG}","allowedUsers":["1"]},
            "matrix":{"enabled":true,"homeserver":"http://127.0.0.1:1","userId":"@bot:local",
                "accessToken":"{env:FIXTURE_MX}","encryption":{"enabled":false},
                "allowedUsers":["@human:local"],"allowedRooms":["!room:local"]},
            "mattermost":{"enabled":true,"url":"http://127.0.0.1:1","token":"{env:FIXTURE_MM}",
                "allowedUsers":["human"],"allowedChannels":["room"]},
            "slack":{"enabled":true,"botToken":"{env:FIXTURE_SB}","appToken":"{env:FIXTURE_SA}",
                "allowedUsers":["U123"]},
            "discord":{"enabled":true,"botToken":"{env:FIXTURE_DC}","allowedUsers":["123"]},
        }}],
    });
    let path = root.join("gateway.json");
    fs::write(&path, manifest.to_string()).unwrap();
    let credentials = [
        (
            "FIXTURE_TG",
            "101:synthetic-credential-telegram",
            "telegram.token",
        ),
        (
            "FIXTURE_MX",
            "synthetic-credential-matrix",
            "matrix.accessToken",
        ),
        (
            "FIXTURE_MM",
            "synthetic-credential-mattermost",
            "mattermost.token",
        ),
        (
            "FIXTURE_SB",
            "synthetic-credential-slack-bot",
            "slack.botToken",
        ),
        (
            "FIXTURE_SA",
            "synthetic-credential-slack-app",
            "slack.appToken",
        ),
        (
            "FIXTURE_DC",
            "synthetic-credential-discord",
            "discord.botToken",
        ),
    ];
    let run = async |missing: Option<(&str, &str)>, unsupported_sdk: bool| {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"));
        command
            .current_dir(&root)
            .env_clear()
            .env("RUST_LOG", "trace");
        for (name, value, _) in credentials {
            if missing.map(|(name, _)| name) != Some(name) {
                command.env(name, value);
            }
        }
        let output = tokio::time::timeout(
            Duration::from_secs(10),
            command
                .args(["--check-config", "--config"])
                .arg(&path)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("offline configuration check timed out")
        .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            !stdout.contains("synthetic-credential-") && !stderr.contains("synthetic-credential-")
        );
        if unsupported_sdk {
            assert!(!output.status.success());
            assert!(stdout.is_empty());
            assert!(stderr.contains("Enabled connector requires platform-sdks build feature"));
        } else if let Some((name, expected)) = missing {
            assert!(!output.status.success(), "accepted missing {name}");
            assert!(stdout.is_empty());
            assert_eq!(output.status.code(), Some(1));
            assert!(
                stderr.contains(expected),
                "missing {name} lacked its connector field diagnostic: {stderr}"
            );
        } else {
            assert!(output.status.success(), "{stderr}");
            assert!(stdout.contains("no connectors started"), "{stdout}");
        }
        assert_eq!(fs::read_dir(state.join("research")).unwrap().count(), 0);
        assert!(key(&workspace) == before, "workspace state changed");
    };
    if !cfg!(feature = "platform-sdks") {
        // The reduced binary must reject Matrix explicitly. Exercise the same
        // other four bindings without it; hosted default-feature CI covers all five.
        run(None, true).await;
        manifest["agents"][0]["config"]["matrix"]["enabled"] = json!(false);
        fs::write(&path, manifest.to_string()).unwrap();
    }
    run(None, false).await;
    for (name, _, expected) in credentials {
        if cfg!(feature = "platform-sdks") || name != "FIXTURE_MX" {
            run(Some((name, expected)), false).await;
        }
    }
    assert_eq!(fs::read_to_string(path).unwrap(), manifest.to_string());
}

#[tokio::test]
async fn enabled_legacy_web_is_refused_before_binding_or_writing_state() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().canonicalize().unwrap().join("state");
    private_directory(&state);
    private_directory(&state.join("build"));
    let path = root.path().join("gateway.json");
    let lease = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = lease.local_addr().unwrap();
    drop(lease);
    let web = json!({"enabled":true,"host":"127.0.0.1","port":address.port()});
    for manifest in [
        json!({"web":web}),
        json!({"stateDir":state,"agents":[{"id":"build","config":{"web":web}}]}),
    ] {
        fs::write(&path, manifest.to_string()).unwrap();
        for mode in ["--check-config", "--check-startup", "--serve"] {
            let output = tokio::time::timeout(
                Duration::from_secs(5),
                tokio::process::Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
                    .current_dir(root.path())
                    .env_clear()
                    .args([mode, "--config"])
                    .arg(&path)
                    .kill_on_drop(true)
                    .output(),
            )
            .await
            .unwrap()
            .unwrap();
            let diagnostic = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(1), "{mode}: {diagnostic}");
            assert!(
                diagnostic.contains("legacy-web-retired"),
                "{mode}: {diagnostic}"
            );
            assert!(
                diagnostic.contains("Private Workspace"),
                "{mode}: {diagnostic}"
            );
            assert_eq!(fs::read_dir(state.join("build")).unwrap().count(), 0);
            assert!(std::net::TcpListener::bind(address).is_ok());
        }
    }
}

#[test]
fn check_config_rejects_aliased_agent_state() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().canonicalize().unwrap().join("state");
    private_directory(&state);
    private_directory(&state.join("first"));
    std::os::unix::fs::symlink(state.join("first"), state.join("second")).unwrap();
    let config = root.path().join("gateway.json");
    fs::write(
        &config,
        json!({"stateDir":state,"agents":[
            {"id":"first","config":{"telegram":{"enabled":true,"token":"101:fixture-first","allowedUsers":["1"]}}},
            {"id":"second","config":{"telegram":{"enabled":true,"token":"102:fixture-second","allowedUsers":["2"]}}}
        ]})
        .to_string(),
    )
    .unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
        .current_dir(root.path())
        .env_clear()
        .args(["--check-config", "--config"])
        .arg(&config)
        .output()
        .unwrap();
    assert!(
        !result.status.success(),
        "two agents were allowed to share one state directory"
    );
    assert!(String::from_utf8_lossy(&result.stderr).contains("agent state directory"));
    assert_eq!(fs::read_dir(state.join("first")).unwrap().count(), 0);
}

#[test]
fn preflight_checks_absolute_backend_without_spawning_it() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let executable = root.path().join("private-absolute-backend");
    let marker = root.path().join("launched");
    let path = root.path().join("bridge.json");
    let check = |command: &Path| {
        fs::write(
            &path,
            json!({"acp":{"command":command,"args":[marker]},"telegram":{"enabled":true,"token":"1:fixture","allowedUsers":["1"]}}).to_string(),
        )
        .unwrap();
        Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
            .current_dir(root.path())
            .env_clear()
            .args(["--check-config", "--config"])
            .arg(&path)
            .output()
            .unwrap()
    };
    let output = check(&executable);
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("backend executable"), "{stderr}");
    assert!(!stderr.contains("private-absolute-backend"), "{stderr}");
    assert!(output.stdout.is_empty());

    fs::write(&executable, "#!/bin/sh\nprintf 'ran' > \"$1\"\n").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(check(&executable).status.success());
    assert!(!marker.exists(), "offline preflight executed the backend");
    assert!(
        check(Path::new("relative-or-path-command"))
            .status
            .success()
    );
}
