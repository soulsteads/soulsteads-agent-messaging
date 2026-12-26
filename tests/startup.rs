use serde_json::json;
use soulsteads_messaging::config;
use std::{collections::BTreeMap, process::Command};

#[test]
fn project_dotenv_precedence_config_cache_and_connector_overrides() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join(".env"),"WEB_HOST=127.0.0.1\nWEB_PORT=4000\nTELEGRAM_BOT_TOKEN=fixture-token\nexport BOT_LABEL=\"from fixture\"\n").unwrap();
    let ambient = BTreeMap::from([("TELEGRAM_BOT_TOKEN".into(), "ambient-fixture-token".into())]);
    let env = config::project_environment(directory.path(), ambient).unwrap();
    assert_eq!(env["WEB_PORT"], "4000");
    assert_eq!(env["BOT_LABEL"], "from fixture");
    let path = directory.path().join("soulsteads-messaging.json");
    std::fs::write(
        &path,
        json!({"botName":"{env:BOT_LABEL}","telegram":{"token":"config-token"}}).to_string(),
    )
    .unwrap();
    let mut loader = config::Loader::default();
    let mut loaded = loader.load(directory.path(), None, &env).unwrap();
    std::fs::write(&path, "{}").unwrap();
    assert_eq!(loader.load(directory.path(), None, &env).unwrap(), loaded);
    config::apply_runtime_overrides(&mut loaded, &env).unwrap();
    assert_eq!(loaded["telegram"]["token"], "ambient-fixture-token");
    assert_ne!(loaded["web"]["port"], 4000);
    loader.clear();
    assert_eq!(
        loader.load(directory.path(), None, &env).unwrap()["botName"],
        "oc"
    );
}

#[test]
fn loader_reads_explicit_custom_config_path() {
    let directory = tempfile::tempdir().unwrap();
    let custom = directory.path().join("elsewhere/custom.json");
    std::fs::create_dir_all(custom.parent().unwrap()).unwrap();
    std::fs::write(&custom, r#"{"botName":"custom-path-bot"}"#).unwrap();

    let loaded = config::Loader::default()
        .load(directory.path(), Some(&custom), &BTreeMap::new())
        .unwrap();

    assert_eq!(loaded["botName"], "custom-path-bot");
}

#[test]
fn executable_help_version_and_check_do_not_start_services() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("soulsteads-messaging.json"),
        json!({"telegram":{"enabled":true,"token":"1:fixture","allowedUsers":["1"]}})
            .to_string(),
    )
    .unwrap();
    for arguments in [vec!["--help"], vec!["--version"], vec!["--check-config"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
            .args(&arguments)
            .current_dir(directory.path())
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(
            !output.stdout.is_empty(),
            "CLI must implement {arguments:?}"
        );
    }
}

#[test]
fn executable_check_alias_validates_isolated_config_without_starting_backend() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("soulsteads-messaging.json"),
        json!({"acp":{"command":"absent-backend"},"telegram":{"enabled":true,"token":"1:fixture","allowedUsers":["1"]}}).to_string(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
        .arg("--check")
        .current_dir(directory.path())
        .env_clear()
        .env("HOME", directory.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("no connectors started"));
    assert!(!directory.path().join("acp-sessions.json").exists());
}

#[cfg(unix)]
#[test]
fn live_gateway_startup_reports_fixed_categories_without_leaking_context() {
    use std::{
        fs,
        io::{Read, Write},
        net::TcpListener,
        os::unix::fs::DirBuilderExt,
        time::{Duration, Instant},
    };

    let directory = tempfile::Builder::new()
        .prefix("private-startup-path-marker")
        .tempdir()
        .unwrap();
    let state = directory.path().canonicalize().unwrap().join("state");
    for path in [&state, &state.join("worker")] {
        fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let endpoint = format!(
        "http://{}/private-endpoint-marker",
        server.local_addr().unwrap()
    );
    let path = directory.path().join("gateway.json");
    let mut manifest = json!({"stateDir":state,"agents":[{"id":"worker","config":{
        "mattermost":{"enabled":true,"url":endpoint,"token":"private-token-marker","allowedUsers":["fixture"]}
    }}]});
    let write_manifest =
        |manifest: &serde_json::Value| fs::write(&path, manifest.to_string()).unwrap();
    write_manifest(&manifest);
    let run = |mode| {
        let output = Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
            .current_dir(directory.path())
            .env_clear()
            .env("RUST_LOG", "trace")
            .arg(mode)
            .arg("--config")
            .arg(&path)
            .output()
            .unwrap();
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        for marker in [
            "private-startup-path-marker",
            "private-endpoint-marker",
            "private-token-marker",
            "private-response-marker",
        ] {
            assert!(!all.contains(marker), "{mode} exposed a fixture marker");
        }
        (output.status, all)
    };
    let guard = fs::File::open(&state).unwrap();
    guard.try_lock().unwrap();
    assert!(run("--check-config").0.success());
    for mode in ["--check-startup", "--serve"] {
        let (status, output) = run(mode);
        assert_eq!(status.code(), Some(1));
        assert!(
            output.contains("phase=state category=gateway-in-use"),
            "{output}"
        );
    }
    drop(guard);
    assert!(run("--check-startup").0.success());
    assert_eq!(
        server.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    let sessions = state.join("worker/sessions.json");
    fs::write(&sessions, "private-response-marker").unwrap();
    let (status, output) = run("--check-startup");
    assert_eq!(status.code(), Some(1));
    assert!(
        output.contains("phase=state category=session-store"),
        "{output}"
    );
    fs::remove_file(sessions).unwrap();

    manifest["agents"][0]["config"]["acp"] =
        json!({"command":directory.path().join("missing-adapter")});
    write_manifest(&manifest);
    let (status, output) = run("--check-startup");
    assert_eq!(status.code(), Some(1));
    assert!(
        output.contains("phase=adapter category=default-executable"),
        "{output}"
    );
    let adapter = directory.path().join("adapter");
    let marker = directory.path().join("adapter-started");
    fs::write(&adapter, "#!/bin/sh\ntouch adapter-started\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&adapter, fs::Permissions::from_mode(0o700)).unwrap();
    manifest["agents"][0]["config"]["acp"] = json!({"command":adapter});
    write_manifest(&manifest);
    fs::set_permissions(&adapter, fs::Permissions::from_mode(0o600)).unwrap();
    let (status, output) = run("--check-startup");
    assert_eq!(status.code(), Some(1));
    assert!(
        output.contains("phase=adapter category=default-executable"),
        "{output}"
    );
    fs::set_permissions(&adapter, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(run("--check-startup").0.success());
    assert!(!marker.exists());
    assert_eq!(
        server.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    // The live path must still attempt identity exactly here, while the
    // offline paths above must neither identify nor start a consumer.
    let peer = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut socket = loop {
            match server.accept() {
                Ok((socket, _)) => break socket,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(error) => panic!("loopback identity request was not accepted: {error}"),
            }
        };
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut request = vec![];
        while request.len() < 8192 && !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            socket.read_exact(&mut byte).unwrap();
            request.push(byte[0]);
        }
        assert!(request.starts_with(b"GET /private-endpoint-marker/api/v4/users/me "));
        let response = r#"{"message":"private-response-marker"}"#;
        write!(socket, "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{response}", response.len()).unwrap();
    });
    let (status, output) = run("--serve");
    peer.join().unwrap();
    assert_eq!(status.code(), Some(1));
    assert!(
        output.contains("phase=connector platform=mattermost category=identity-check-failed"),
        "{output}"
    );

    fs::write(&path, b"{private-response-marker").unwrap();
    let (status, output) = run("--check-startup");
    assert_eq!(status.code(), Some(1));
    // The specific problem is named (file + parser detail) without
    // echoing file contents or the full path.
    assert!(output.contains("gateway.json"), "{output}");
    assert!(output.contains("valid JSON object"), "{output}");
}

#[cfg(unix)]
#[test]
fn live_and_offline_report_the_same_local_connector_configuration_errors() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("bridge.json");
    let run = |mode| {
        Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
            .current_dir(root.path())
            .env_clear()
            .args([mode, "--config"])
            .arg(&config)
            .output()
            .unwrap()
    };
    for (connector, expected) in [
        (
            json!({"telegram":{"enabled":true,"allowedUsers":["1"]}}),
            "telegram.token is required",
        ),
        (
            json!({"web":{"enabled":true,"port":99999}}),
            "phase=configuration category=legacy-web-retired",
        ),
        (
            json!({"slack":{"enabled":true,"allowedUsers":["fixture"]}}),
            "SLACK_BOT_TOKEN is missing",
        ),
    ] {
        let mut settings = connector;
        settings["acp"] = json!({"command":"/bin/sh"});
        std::fs::write(&config, settings.to_string()).unwrap();
        for mode in ["--check-startup", "--serve"] {
            let result = run(mode);
            assert_eq!(result.status.code(), Some(1));
            let stderr = String::from_utf8(result.stderr).unwrap();
            assert!(stderr.contains(expected), "{mode}: {stderr}");
        }
    }
}
