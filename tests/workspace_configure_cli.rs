#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

fn executable(path: &Path) {
    // A setup-only fixture. Its marker makes accidental execution obvious.
    fs::write(path, "#!/bin/sh\nprintf 'unexpected-launch' >&2\nexit 91\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn command(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"));
    cmd.current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("PATH", format!("{}:/usr/bin:/bin", root.display()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn run(root: &Path, args: &[&str], input: Option<&str>) -> Output {
    let mut child = command(root).args(args).spawn().unwrap();
    if let Some(input) = input {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
    } else {
        child.stdin.take();
    }
    let output = child.wait_with_output().unwrap();
    for bytes in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(bytes);
        assert!(
            !text.contains("synthetic_private") && !text.contains("unexpected-launch"),
            "Private data or fixture execution appeared in output"
        );
    }
    output
}

fn success(output: Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn configure(root: &Path, args: &[&str], input: Option<&str>) -> Output {
    let mut invocation = vec!["workspace", "configure"];
    invocation.extend(args);
    run(root, &invocation, input)
}

fn manifest(root: &Path) -> PathBuf {
    root.join(".soulsteads/messaging/workspace/workspace.json")
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn configure_fresh_workspace_without_browser_or_starting_provider() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    executable(&root.join("codex"));
    executable(&root.join("pi"));
    success(run(
        &root,
        &["workspace", "setup", "--prepare", "--backend", "codex"],
        None,
    ));
    let path = manifest(&root);
    let original = fs::read(&path).unwrap();
    let key_path = path.parent().unwrap().join("login-key");
    let key = fs::read(&key_path).unwrap();

    // Enable and enroll a bot atomically; missing admission must not publish.
    let failed = configure(
        &root,
        &["connector", "telegram", "--enable", "--details-stdin"],
        Some(r#"{"token":"123:synthetic_private"}"#),
    );
    assert!(!failed.status.success());
    assert_eq!(fs::read(&path).unwrap(), original);
    let enabled = configure(
        &root,
        &[
            "connector",
            "telegram",
            "--enable",
            "--allow-user",
            "123",
            "--details-stdin",
        ],
        Some(r#"{"token":"123:synthetic_private","threadIsolation":true}"#),
    );
    assert!(
        String::from_utf8_lossy(&enabled.stdout)
            .contains("No live provider or connector connection was tested")
    );
    success(enabled);
    let first = read(&path);
    assert_eq!(
        first["agents"][0]["config"]["telegram"],
        json!({"enabled":true,"allowedUsers":["123"],"token":"123:synthetic_private","threadIsolation":true})
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(fs::read(&key_path).unwrap(), key);
    let saved = fs::read(&path).unwrap();

    for input in [
        r#"{"token":"synthetic_private","token":"duplicate"}"#,
        r#"{"token":"synthetic_private","allowAllUsers":true}"#,
        r#"{"token":"synthetic_private","enabled":true}"#,
    ] {
        let out = configure(
            &root,
            &["connector", "telegram", "--enable", "--details-stdin"],
            Some(input),
        );
        assert!(!out.status.success());
        assert_eq!(fs::read(&path).unwrap(), saved);
    }
    let status = run(&root, &["workspace", "connectors", "--json"], None);
    assert!(status.status.success());
    assert!(String::from_utf8_lossy(&status.stdout).contains("saved_manifest"));
    // Configuration is offline, even if a connector has a configured token.
    success(configure(
        &root,
        &["connector", "telegram", "--disable"],
        None,
    ));
    success(configure(
        &root,
        &[
            "backend",
            "pi",
            "--model",
            "fixture-model",
            "--reasoning-effort",
            "low",
        ],
        None,
    ));
    let latest = read(&path);
    assert_eq!(latest["agents"][0]["config"]["acp"]["defaultBackend"], "pi");
    assert_eq!(
        latest["agents"][0]["config"]["acp"]["backends"]["pi"]["sessionDefaults"],
        json!({"model":"fixture-model","reasoningEffort":"low"})
    );
    assert_eq!(
        latest["agents"][0]["config"]["telegram"]["token"],
        "123:synthetic_private"
    );
    let saved_status = configure(&root, &["status", "--json"], None);
    assert!(saved_status.status.success());
    let ready: Value = serde_json::from_slice(&saved_status.stdout).unwrap();
    assert_eq!(ready["connectionVerified"], false);
    assert_eq!(ready["agent"]["defaultBackend"], "pi");
    assert!(
        ready["agent"]["backends"]
            .as_array()
            .unwrap()
            .iter()
            .any(|backend| backend["id"] == "pi"
                && backend["sessionDefaults"]["model"] == "fixture-model")
    );
    success(run(
        &root,
        &["--config", path.to_str().unwrap(), "--check-config"],
        None,
    ));
    let saved_after_edits = fs::read(&path).unwrap();
    success(run(&root, &["workspace", "setup", "--prepare"], None));
    assert_eq!(fs::read(&path).unwrap(), saved_after_edits);
    assert_eq!(fs::read(&key_path).unwrap(), key);

    // Gateway lock is held throughout --serve. A stopped-host edit cannot
    // overwrite a running gateway or alter its owner setup.
    let _active = fs::File::open(path.parent().unwrap().join("state")).unwrap();
    _active.try_lock().unwrap();
    let before = fs::read(&path).unwrap();
    let blocked = configure(&root, &["backend", "codex"], None);
    assert!(!blocked.status.success());
    assert!(String::from_utf8_lossy(&blocked.stderr).contains("Stop Messaging"));
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn native_endpoint_enrollment_retains_baseline_credentials_and_never_probes() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    executable(&root.join("soulsteads-harness"));
    let home = root.join("harness-home");
    let project = root.join("project");
    for directory in [&home, &project] {
        fs::create_dir(directory).unwrap();
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let toml = root.join("harness.toml");
    fs::write(&toml, format!("[provider]\nbase_url_env = \"HARNESS_BASE_URL\"\nmodel = \"fixture-model\"\napi_key_env = \"QA_KEY\"\n[grants]\nworkspace = {:?}\n", project)).unwrap();
    fs::set_permissions(&toml, fs::Permissions::from_mode(0o600)).unwrap();
    let baseline = "http://127.0.0.1:18899/v1";
    let prepared = command(&root)
        .env("HARNESS_BASE_URL", baseline)
        .env("QA_KEY", "synthetic_private")
        .args([
            "workspace",
            "setup",
            "--prepare",
            "--backend",
            "soulsteads",
            "--harness-config",
            toml.to_str().unwrap(),
            "--harness-home",
            home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    success(prepared);
    let path = manifest(&root);
    let original = fs::read(&path).unwrap();
    let configure_endpoint = |args: &[&str], input: Option<&str>| {
        let mut cmd = command(&root);
        let mut child = cmd
            .env("HARNESS_BASE_URL", baseline)
            .env("QA_KEY", "synthetic_private")
            .args(["workspace", "configure", "endpoint"])
            .args(args)
            .spawn()
            .unwrap();
        if let Some(input) = input {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
        } else {
            drop(child.stdin.take());
        }
        let out = child.wait_with_output().unwrap();
        for bytes in [&out.stdout, &out.stderr] {
            let text = String::from_utf8_lossy(bytes);
            assert!(
                !text.contains("synthetic_private")
                    && !text.contains(baseline)
                    && !text.contains("unexpected-launch")
            );
        }
        out
    };
    let wrong = configure_endpoint(
        &["baseline", "--enroll-stdin"],
        Some(r#"{"baseUrl":"http://127.0.0.1:19999/v1","model":"fixture-model"}"#),
    );
    assert!(!wrong.status.success());
    assert_eq!(fs::read(&path).unwrap(), original);
    success(configure_endpoint(
        &["baseline", "--enroll-stdin"],
        Some(&json!({"baseUrl":baseline,"model":"fixture-model"}).to_string()),
    ));
    let after = fs::read(&path).unwrap();
    for url in [
        "http://example.invalid/v1",
        "https://user:synthetic_private@example.invalid/v1",
        "https://example.invalid/v1?key=synthetic_private",
    ] {
        let output = configure_endpoint(
            &["other", "--enroll-stdin"],
            Some(&json!({"baseUrl":url,"model":"fixture-model"}).to_string()),
        );
        assert!(!output.status.success());
        assert_eq!(fs::read(&path).unwrap(), after);
    }
    let next = "http://127.0.0.1:19999/v1";
    success(configure_endpoint(
        &["next", "--enroll-stdin"],
        Some(&json!({"baseUrl":next,"model":"next-model"}).to_string()),
    ));
    let native = |document: Value| -> Value {
        document["agents"][0]["config"]["acp"]["backends"]["soulsteads"].clone()
    };
    let staged = native(read(&path));
    assert_eq!(staged["env"]["HARNESS_BASE_URL"], baseline);
    assert_eq!(staged["workspaceHarnessProvider"]["baseline"], "baseline");
    success(configure_endpoint(&["next"], None));
    let selected = native(read(&path));
    assert_eq!(selected["env"]["HARNESS_BASE_URL"], next);
    assert_eq!(selected["env"]["QA_KEY"], "{env:QA_KEY}");
    assert_eq!(selected["sessionDefaults"]["model"], "next-model");
    assert_eq!(selected["workspaceHarnessProvider"]["baseline"], "baseline");
    let status = command(&root)
        .env("QA_KEY", "synthetic_private")
        .args(["workspace", "configure", "status"])
        .output()
        .unwrap();
    assert!(status.status.success());
    let status_text = String::from_utf8_lossy(&status.stdout);
    assert!(status_text.contains("next (selected)") && status_text.contains("baseline"));
    for hidden in [next, baseline, "synthetic_private", "QA_KEY"] {
        assert!(!status_text.contains(hidden));
    }
    success(configure_endpoint(&["baseline"], None));
    assert_eq!(native(read(&path))["env"]["HARNESS_BASE_URL"], baseline);
    // Repeat setup after a chosen endpoint literal is retained. The original
    // HARNESS_BASE_URL environment variable is no longer needed for this
    // saved preset, but the reviewed config, home and credential ref remain.
    let saved = fs::read(&path).unwrap();
    let key = fs::read(path.parent().unwrap().join("login-key")).unwrap();
    success(
        command(&root)
            .env("QA_KEY", "synthetic_private")
            .args(["workspace", "setup", "--prepare"])
            .output()
            .unwrap(),
    );
    for key_flag in ["--harness-config", "--harness-home"] {
        let mismatch = command(&root)
            .env("QA_KEY", "synthetic_private")
            .args([
                "workspace",
                "setup",
                "--prepare",
                "--backend",
                "soulsteads",
                key_flag,
                root.join("wrong").to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(!mismatch.status.success());
        assert!(
            String::from_utf8_lossy(&mismatch.stderr)
                .contains("Existing Workspace settings differ")
        );
        assert_eq!(fs::read(&path).unwrap(), saved);
        assert_eq!(
            fs::read(path.parent().unwrap().join("login-key")).unwrap(),
            key
        );
    }
    assert_eq!(fs::read(&path).unwrap(), saved);
    assert_eq!(
        fs::read(path.parent().unwrap().join("login-key")).unwrap(),
        key
    );
    assert!(fs::read_dir(home).unwrap().next().is_none());
}

struct GatewayService(std::process::Child);
impl Drop for GatewayService {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
impl GatewayService {
    async fn stop(mut self) {
        // SAFETY: the unreaped child belongs to this disposable fixture.
        assert_eq!(unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) }, 0);
        for _ in 0..200 {
            if let Some(status) = self.0.try_wait().unwrap() {
                assert!(status.success());
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("fixture gateway did not stop");
    }
}

fn regular_tree(path: &Path) -> std::collections::BTreeMap<PathBuf, (u32, Vec<u8>)> {
    fn visit(
        root: &Path,
        path: &Path,
        rows: &mut std::collections::BTreeMap<PathBuf, (u32, Vec<u8>)>,
    ) {
        for entry in fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            if metadata.is_dir() {
                visit(root, &path, rows);
            } else if metadata.is_file() {
                rows.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    (metadata.permissions().mode(), fs::read(path).unwrap()),
                );
            }
        }
    }
    let mut rows = std::collections::BTreeMap::new();
    visit(path, path, &mut rows);
    rows
}

#[tokio::test]
async fn configure_reviewed_directory_then_run_real_fixture_from_both_approved_choices() {
    use reqwest::{Client, StatusCode};
    use std::time::Duration;
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    executable(&root.join("opencode"));
    // Obtain a disposable loopback port. Nothing external is contacted.
    let reserve = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = reserve.local_addr().unwrap().port();
    let origin = format!("http://127.0.0.1:{port}");
    drop(reserve);
    success(run(
        &root,
        &[
            "workspace",
            "setup",
            "--prepare",
            "--backend",
            "opencode",
            "--port",
            &port.to_string(),
        ],
        None,
    ));
    let path = manifest(&root);
    let setup_root = path.parent().unwrap();
    let generated = setup_root.join("files");
    let project = root.join("project");
    let profile = root.join(".hermes");
    let reviewed = root.join("reviewed-cwd");
    let unconfirmed = root.join("unconfirmed");
    let writable = root.join("writable");
    let alias = root.join("alias");
    for directory in [&project, &profile, &reviewed, &unconfirmed, &writable] {
        fs::create_dir(directory).unwrap();
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::set_permissions(&writable, fs::Permissions::from_mode(0o777)).unwrap();
    std::os::unix::fs::symlink(&project, &alias).unwrap();
    fs::write(profile.join("config.yaml"), "private: never-read-fixture\n").unwrap();
    fs::write(profile.join("SOUL.md"), "profile-fixture\n").unwrap();
    for name in ["AGENTS.md", "SOUL.md", "IDENTITY.md"] {
        fs::write(unconfirmed.join(name), "unconfirmed-fixture\n").unwrap();
    }
    let profiles_before = regular_tree(&profile);
    let key = fs::read_to_string(setup_root.join("login-key")).unwrap();
    let key = key.trim().to_owned();
    let audit = root.join("rpc-audit.jsonl");
    let cwd_audit = root.join("cwd-audit");
    // Test-only fixture launch, not provider setup: the actual binary receives
    // the real cwd through ACP and records its OS cwd at process start.
    let mut fixture = read(&path);
    fixture["agents"][0]["config"]["acp"]["command"] = json!(env!("CARGO_BIN_EXE_acp-fixture"));
    fixture["agents"][0]["config"]["acp"]["args"] = json!([]);
    fixture["agents"][0]["config"]["acp"]["env"] =
        json!({"ACP_FIXTURE_RPC_AUDIT":audit,"ACP_FIXTURE_CWD_AUDIT":cwd_audit});
    fixture["agents"][0]["config"]["rateLimitSeconds"] = json!(0);
    fixture["privateWorkspace"]["backendChoices"] = json!({"local":["opencode"]});
    fs::write(&path, serde_json::to_vec(&fixture).unwrap()).unwrap();

    let original = fs::read(&path).unwrap();
    for refused in [
        &alias,
        &writable,
        &profile,
        &unconfirmed,
        &setup_root.join("state"),
    ] {
        let result = configure(
            &root,
            &["directory", "invalid", "--path", refused.to_str().unwrap()],
            None,
        );
        assert!(!result.status.success());
        assert_eq!(fs::read(&path).unwrap(), original);
    }
    success(configure(
        &root,
        &["directory", "project", "--path", project.to_str().unwrap()],
        None,
    ));
    let selected = read(&path);
    assert_eq!(
        selected["agents"][0]["config"]["acp"]["agentHome"],
        json!(project)
    );
    assert_eq!(
        selected["privateWorkspace"]["directoryChoices"]["local"]["previous"]["path"],
        json!(generated)
    );
    assert_eq!(
        selected["privateWorkspace"]["directoryChoices"]["local"]["project"]["path"],
        json!(project)
    );
    assert_eq!(regular_tree(&profile), profiles_before);

    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    async fn start(
        root: &Path,
        path: &Path,
        client: &Client,
        origin: &str,
        key: &str,
    ) -> (GatewayService, String) {
        let mut service = GatewayService(
            command(root)
                .args(["--serve", "--config", path.to_str().unwrap()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        for _ in 0..150 {
            assert!(
                service.0.try_wait().unwrap().is_none(),
                "disposable gateway exited"
            );
            if client
                .get(format!("{origin}/login"))
                .send()
                .await
                .is_ok_and(|response| response.status() == StatusCode::OK)
            {
                let login = client
                    .post(format!("{origin}/login"))
                    .header("Origin", origin)
                    .form(&[("access_key", key)])
                    .send()
                    .await
                    .unwrap();
                assert_eq!(login.status(), StatusCode::SEE_OTHER);
                let cookie = login.headers()["set-cookie"]
                    .to_str()
                    .unwrap()
                    .split(';')
                    .next()
                    .unwrap()
                    .to_owned();
                return (service, cookie);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("disposable gateway unavailable");
    }
    async fn chat(client: &Client, origin: &str, cookie: &str) -> Value {
        client
            .get(format!("{origin}/api/agents/local/chat"))
            .header("Cookie", cookie)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }
    async fn reply(client: &Client, origin: &str, cookie: &str, revision: Value) -> Value {
        let response = client
            .post(format!("{origin}/api/agents/local/chat/turns"))
            .header("Origin", origin)
            .header("Cookie", cookie)
            .json(&json!({"revision":revision,"text":"followup"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        for _ in 0..200 {
            let current = chat(client, origin, cookie).await;
            if let Some(last) = current["turns"].as_array().unwrap().last() {
                if last["state"] == "completed" {
                    assert_eq!(last["reply"], "followed");
                    return current;
                }
                assert!(matches!(last["state"].as_str(), Some("running" | "queued")));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("fixture reply incomplete");
    }
    let (service, cookie) = start(&root, &path, &client, &origin, &key).await;
    assert!(!audit.exists() && !cwd_audit.exists());
    let first = reply(&client, &origin, &cookie, json!(0)).await;
    assert_eq!(
        fs::read_to_string(&cwd_audit).unwrap().trim(),
        project.to_str().unwrap()
    );
    assert!(
        fs::read_to_string(&audit)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .any(|event| event["method"] == "session/new"
                && event["params"]["cwd"] == json!(project))
    );
    // Active service locks stop an edit; after graceful stop, config changes
    // leave private state and login files unchanged.
    let frozen = fs::read(&path).unwrap();
    let active_edit = configure(&root, &["directory", "previous"], None);
    assert!(!active_edit.status.success());
    assert_eq!(fs::read(&path).unwrap(), frozen);
    service.stop().await;
    let state = regular_tree(&setup_root.join("state"));
    let workspace = regular_tree(&setup_root.join("workspace"));
    success(configure(
        &root,
        &[
            "directory",
            "reviewed",
            "--path",
            profile.to_str().unwrap(),
            "--working-directory",
            reviewed.to_str().unwrap(),
        ],
        None,
    ));
    assert_eq!(regular_tree(&setup_root.join("state")), state);
    assert_eq!(regular_tree(&setup_root.join("workspace")), workspace);
    assert_eq!(regular_tree(&profile), profiles_before);
    let saved_status = configure(&root, &["status", "--json"], None);
    assert!(saved_status.status.success());
    let rendered = String::from_utf8_lossy(&saved_status.stdout);
    assert!(!rendered.contains(root.to_str().unwrap()) && !rendered.contains("never-read-fixture"));
    let ready: Value = serde_json::from_slice(&saved_status.stdout).unwrap();
    assert_eq!(ready["agent"]["directory"]["selected"], "reviewed");

    let (service, cookie) = start(&root, &path, &client, &origin, &key).await;
    let retained = chat(&client, &origin, &cookie).await;
    assert_eq!(retained["id"], first["id"]);
    assert_eq!(retained["turns"], first["turns"]);
    // Explicitly create a new chat through the existing approved backend
    // workflow; never silently rebind the earlier conversation to another cwd.
    let created = client.post(format!("{origin}/api/agents/local/chat/new"))
        .header("Origin",&origin).header("Cookie",&cookie)
        .json(&json!({"conversation":retained["id"],"revision":retained["revision"],"backend":"opencode","archive_previous":true}))
        .send().await.unwrap();
    assert_eq!(created.status(), StatusCode::OK);
    let empty = chat(&client, &origin, &cookie).await;
    assert_ne!(empty["id"], first["id"]);
    assert!(empty["turns"].as_array().unwrap().is_empty());
    reply(&client, &origin, &cookie, empty["revision"].clone()).await;
    let process_cwds = fs::read_to_string(&cwd_audit).unwrap();
    assert_eq!(
        process_cwds.lines().collect::<Vec<_>>(),
        [project.to_str().unwrap(), reviewed.to_str().unwrap()]
    );
    let requests: Vec<Value> = fs::read_to_string(&audit)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    let cwd_values: Vec<_> = requests
        .iter()
        .filter(|event| event["method"] == "session/new")
        .map(|event| event["params"]["cwd"].clone())
        .collect();
    assert_eq!(cwd_values, [json!(project), json!(reviewed)]);
    service.stop().await;
    success(configure(&root, &["directory", "previous"], None));
    assert_eq!(
        read(&path)["agents"][0]["config"]["acp"]["agentHome"],
        json!(generated)
    );
    assert_eq!(regular_tree(&profile), profiles_before);
}

#[test]
fn all_connector_setup_paths_are_staged_and_never_claim_verified_delivery() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    executable(&root.join("codex"));
    success(run(
        &root,
        &["workspace", "setup", "--prepare", "--backend", "codex"],
        None,
    ));
    let path = manifest(&root);

    let missing = configure(&root, &["test", "telegram", "--json"], None);
    assert!(!missing.status.success());
    let missing: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(
        missing,
        json!({"source":"saved_manifest","status":"missing","readyToEnable":false,"consumerStarted":false})
    );
    // The saved token has the existing path-safe syntax but a secret beyond
    // Connector's limit. Its real constructor must reject locally, without
    // starting an external consumer or touching saved credentials.
    let incompatible = json!({"token":format!("123:synthetic_private_{}", "a".repeat(129))}).to_string();
    success(configure(
        &root,
        &[
            "connector",
            "telegram",
            "--disable",
            "--allow-user",
            "123",
            "--details-stdin",
        ],
        Some(&incompatible),
    ));
    let before = fs::read(&path).unwrap();
    let invalid = configure(&root, &["test", "telegram", "--json"], None);
    assert!(!invalid.status.success());
    let result: Value = serde_json::from_slice(&invalid.stdout).unwrap();
    assert_eq!(
        result,
        json!({"source":"saved_manifest","status":"invalid_or_unreachable","readyToEnable":false,"consumerStarted":false})
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    let legacy_probe = run(
        &root,
        &[
            "workspace",
            "test-telegram",
            "--agent",
            "local",
            "--json",
            "--config",
            path.to_str().unwrap(),
        ],
        None,
    );
    assert!(!legacy_probe.status.success());
    let result: Value = serde_json::from_slice(&legacy_probe.stdout).unwrap();
    assert_eq!(
        result,
        json!({"source":"saved_manifest","status":"credential_or_connection_failed","consumerStarted":false})
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    // The effective Matrix default does not count as host-reviewed setup.
    success(configure(
        &root,
        &[
            "connector",
            "matrix",
            "--allow-user",
            "@fixture:example.invalid",
            "--details-stdin",
        ],
        Some(r#"{"accessToken":"synthetic_private_matrix"}"#),
    ));
    let status = configure(&root, &["status", "--json"], None);
    assert!(status.status.success());
    let value: Value = serde_json::from_slice(&status.stdout).unwrap();
    let matrix = value["agent"]["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "matrix")
        .unwrap();
    assert_eq!(matrix["setupConfigured"], false);
    assert_eq!(matrix["connectionVerified"], false);
    let saved = fs::read(&path).unwrap();
    let implicit = configure(&root, &["connector", "matrix", "--enable"], None);
    assert!(!implicit.status.success());
    assert_eq!(fs::read(&path).unwrap(), saved);
    let implicit_probe = configure(&root, &["test", "matrix", "--json"], None);
    assert!(!implicit_probe.status.success());
    assert_eq!(fs::read(&path).unwrap(), saved);

    for (id, user, detail, platform_sdks) in [
        (
            "telegram",
            "123",
            json!({"token":"123:synthetic_private_telegram"}),
            false,
        ),
        (
            "slack",
            "U123",
            json!({"botToken":"synthetic_private_slack_bot","appToken":"synthetic_private_slack_app"}),
            false,
        ),
        (
            "discord",
            "123456789",
            json!({"botToken":"synthetic_private_discord"}),
            false,
        ),
        (
            "mattermost",
            "fixture-user",
            json!({"token":"synthetic_private_mattermost","url":"http://127.0.0.1:18789","teamName":"fixture-team"}),
            false,
        ),
        (
            "matrix",
            "@fixture:example.invalid",
            json!({"accessToken":"synthetic_private_matrix","homeserver":"http://127.0.0.1:18790"}),
            true,
        ),
        (
            "whatsapp",
            "15550000000",
            json!({"respondToOthers":false}),
            true,
        ),
    ] {
        let before = fs::read(&path).unwrap();
        let staged = configure(
            &root,
            &[
                "connector",
                id,
                "--enable",
                "--allow-user",
                user,
                "--details-stdin",
            ],
            Some(&detail.to_string()),
        );
        if platform_sdks && !cfg!(feature = "platform-sdks") {
            assert!(!staged.status.success(), "unsupported build admitted {id}");
            assert_eq!(fs::read(&path).unwrap(), before);
            continue;
        }
        success(staged);
        let document = read(&path);
        assert_eq!(document["agents"][0]["config"][id]["enabled"], true);
        assert_eq!(
            document["agents"][0]["config"][id]["allowedUsers"],
            json!([user])
        );
        for (key, value) in detail.as_object().unwrap() {
            assert_eq!(&document["agents"][0]["config"][id][key], value);
        }
        success(run(
            &root,
            &["--config", path.to_str().unwrap(), "--check-config"],
            None,
        ));
        let status = configure(&root, &["status", "--json"], None);
        assert!(status.status.success());
        let text = String::from_utf8_lossy(&status.stdout);
        assert!(!text.contains("127.0.0.1:18789") && !text.contains("127.0.0.1:18790"));
        let value: Value = serde_json::from_slice(&status.stdout).unwrap();
        let connector = value["agent"]["connectors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        assert_eq!(connector["enabledInConfig"], true);
        assert_eq!(connector["setupConfigured"], true);
        assert_eq!(connector["connectionVerified"], false);
        assert_eq!(connector["liveStatus"]["state"], "not_checked");
        if id == "whatsapp" {
            assert_eq!(connector["usesPairing"], true);
            assert!(connector.get("credentialRequirements").is_none());
        }
        let saved = fs::read(&path).unwrap();
        let wrong = configure(
            &root,
            &["connector", id, "--details-stdin"],
            Some(r#"{"credential":"synthetic_private_wrong"}"#),
        );
        assert!(!wrong.status.success());
        assert_eq!(fs::read(&path).unwrap(), saved);
        success(configure(&root, &["connector", id, "--disable"], None));
    }

    // Credential references can be configured privately without storing their resolved values.
    let mut child = command(&root)
        .env("QA_PRIVATE_BOT", "123:synthetic_private_reference")
        .args([
            "workspace",
            "configure",
            "connector",
            "telegram",
            "--enable",
            "--allow-user",
            "123",
            "--details-stdin",
        ])
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(br#"{"token":"{env:QA_PRIVATE_BOT}"}"#)
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    for bytes in [&output.stdout, &output.stderr, &fs::read(&path).unwrap()] {
        assert!(!String::from_utf8_lossy(bytes).contains("synthetic_private_reference"));
    }
    assert_eq!(
        read(&path)["agents"][0]["config"]["telegram"]["token"],
        "{env:QA_PRIVATE_BOT}"
    );
    // Host-authored allow-all must not silently make a newly supplied list
    // decorative. Keep the existing policy and refuse the misleading edit.
    let mut manifest = read(&path);
    manifest["agents"][0]["config"]["telegram"]["enabled"] = false.into();
    manifest["agents"][0]["config"]["telegram"]["allowAllUsers"] = true.into();
    fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let before = fs::read(&path).unwrap();
    let denied = configure(
        &root,
        &["connector", "telegram", "--allow-user", "456"],
        None,
    );
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("host allow-all policy"));
    assert_eq!(fs::read(&path).unwrap(), before);
}

struct SetupTerminal {
    master: fs::File,
    slave: fs::File,
    child: std::process::Child,
    transcript: Vec<u8>,
    cursor: usize,
}
impl SetupTerminal {
    fn start(root: &Path) -> Self {
        Self::start_args(
            root,
            &[
                "workspace",
                "configure",
                "connector",
                "telegram",
                "--interactive",
            ],
            &[],
        )
    }

    fn start_args(root: &Path, args: &[&str], env: &[(&str, &str)]) -> Self {
        use std::os::fd::FromRawFd;
        use std::os::unix::process::CommandExt;
        let mut master = -1;
        let mut slave = -1;
        // SAFETY: openpty writes its two descriptors on success; no
        // caller-provided name/settings/window-size buffers are needed.
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            },
            0
        );
        let (master, slave) =
            unsafe { (fs::File::from_raw_fd(master), fs::File::from_raw_fd(slave)) };
        use std::os::fd::AsRawFd;
        for fd in [master.as_raw_fd(), slave.as_raw_fd()] {
            assert_eq!(
                unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
                0
            );
        }
        let mut cmd = command(root);
        cmd.args(args)
            .envs(env.iter().copied())
            .stdin(Stdio::from(slave.try_clone().unwrap()))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave.try_clone().unwrap()));
        // SAFETY: only async-signal-safe syscalls run in pre_exec. Assign the
        // new child a controlling disposable terminal for /dev/tty prompts.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            })
        };
        let terminal = Self {
            master,
            slave,
            child: cmd.spawn().unwrap(),
            transcript: Vec::new(),
            cursor: 0,
        };
        assert!(
            terminal.echo_enabled(),
            "fixture terminal must begin with echo"
        );
        terminal
    }

    fn echo_enabled(&self) -> bool {
        use std::os::fd::AsRawFd;
        let mut settings = std::mem::MaybeUninit::<libc::termios>::uninit();
        assert_eq!(
            unsafe { libc::tcgetattr(self.slave.as_raw_fd(), settings.as_mut_ptr()) },
            0
        );
        unsafe { settings.assume_init() }.c_lflag & libc::ECHO != 0
    }

    fn read_available(&mut self, timeout: i32) -> bool {
        use std::io::Read;
        use std::os::fd::AsRawFd;
        let mut fd = libc::pollfd {
            fd: self.master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut fd, 1, timeout) };
        if ready <= 0 || fd.revents & libc::POLLIN == 0 {
            return false;
        }
        let mut data = [0; 1024];
        let count = self.master.read(&mut data).unwrap();
        self.transcript.extend_from_slice(&data[..count]);
        count != 0
    }

    fn until(&mut self, prompt: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while !String::from_utf8_lossy(&self.transcript).contains(prompt) {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for safe prompt {prompt}"
            );
            self.read_available(100);
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "interactive setup exited before safe prompt {prompt}"
            );
        }
    }

    fn next(&mut self, prompt: &str) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            if let Some(index) = self.transcript[self.cursor..]
                .windows(prompt.len())
                .position(|slice| slice == prompt.as_bytes())
            {
                self.cursor += index + prompt.len();
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for safe wizard prompt {prompt}"
            );
            self.read_available(100);
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "wizard exited before prompt {prompt}"
            );
        }
    }

    fn step(&mut self, prompt: &str, answer: &[u8]) {
        self.next(prompt);
        self.answer(answer);
    }

    fn answer(&mut self, data: &[u8]) {
        self.master.write_all(data).unwrap();
    }

    fn finish(&mut self) -> std::process::ExitStatus {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            self.read_available(50);
            if let Some(status) = self.child.try_wait().unwrap() {
                while self.read_available(20) {}
                assert!(
                    self.echo_enabled(),
                    "interactive process failed to restore terminal echo"
                );
                return status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "interactive setup did not exit"
            );
        }
    }
}

impl Drop for SetupTerminal {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[test]
fn live_pty_connector_wizard_hides_credentials_and_cancel_never_saves() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    executable(&root.join("codex"));
    success(run(
        &root,
        &["workspace", "setup", "--prepare", "--backend", "codex"],
        None,
    ));
    let path = manifest(&root);
    let original = fs::read(&path).unwrap();
    // A piped invocation must not unexpectedly start prompting.
    let piped = configure(&root, &["connector", "telegram", "--interactive"], None);
    assert!(!piped.status.success());
    assert_eq!(fs::read(&path).unwrap(), original);

    let mut accepted = SetupTerminal::start(&root);
    accepted.until("Allowed user IDs");
    accepted.answer(b"123,456\n");
    accepted.until("Bot token (hidden");
    assert!(!accepted.echo_enabled());
    accepted.answer(b"123:synthetic_private_pty\n");
    accepted.until("Enable this connector");
    assert!(accepted.echo_enabled());
    accepted.answer(b"y\n");
    accepted.until("Save these settings");
    accepted.answer(b"y\n");
    assert!(accepted.finish().success());
    assert!(!String::from_utf8_lossy(&accepted.transcript).contains("synthetic_private_pty"));
    let configured = read(&path);
    assert_eq!(
        configured["agents"][0]["config"]["telegram"]["token"],
        "123:synthetic_private_pty"
    );
    assert_eq!(
        configured["agents"][0]["config"]["telegram"]["allowedUsers"],
        json!(["123", "456"])
    );
    assert_eq!(
        configured["agents"][0]["config"]["telegram"]["enabled"],
        true
    );
    let ready = configure(&root, &["status", "--json"], None);
    assert!(ready.status.success());
    let value: Value = serde_json::from_slice(&ready.stdout).unwrap();
    let telegram = value["agent"]["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "telegram")
        .unwrap();
    assert_eq!(telegram["setupConfigured"], true);
    assert_eq!(telegram["connectionVerified"], false);

    let frozen = fs::read(&path).unwrap();
    for cancel in [b'\x03', b'\x04'] {
        let mut terminal = SetupTerminal::start(&root);
        terminal.until("Allowed user IDs");
        terminal.answer(b"789\n");
        terminal.until("Bot token (hidden");
        assert!(!terminal.echo_enabled());
        terminal.answer(&[cancel]);
        assert!(!terminal.finish().success());
        assert_eq!(fs::read(&path).unwrap(), frozen);
    }
    for (token, confirm) in [
        (
            b"123:synthetic_private_declined\n".as_slice(),
            b"n\n".as_slice(),
        ),
        (
            b"invalid synthetic_private_pty\n".as_slice(),
            b"y\n".as_slice(),
        ),
    ] {
        let mut terminal = SetupTerminal::start(&root);
        terminal.until("Allowed user IDs");
        terminal.answer(b"789\n");
        terminal.until("Bot token (hidden");
        terminal.answer(token);
        terminal.until("Enable this connector");
        terminal.answer(b"y\n");
        terminal.until("Save these settings");
        terminal.answer(confirm);
        assert!(!terminal.finish().success());
        assert!(!String::from_utf8_lossy(&terminal.transcript).contains("synthetic_private"));
        assert_eq!(fs::read(&path).unwrap(), frozen);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_explicit_identity_probe_accepts_resolved_host_reference_and_refuses_changed_source() {
    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::get,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    executable(&root.join("codex"));
    success(run(
        &root,
        &["workspace", "setup", "--prepare", "--backend", "codex"],
        None,
    ));
    let path = manifest(&root);
    let env_path = root.join(".env");
    fs::write(&env_path, "QA_MATTERMOST=synthetic_private_identity\n").unwrap();
    fs::set_permissions(&env_path, fs::Permissions::from_mode(0o600)).unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(AtomicUsize::new(0));
    let count = requests.clone();
    let changed = env_path.clone();
    let router = Router::new().route(
        "/api/v4/users/me",
        get(move |headers: HeaderMap| {
            let count = count.clone();
            let changed = changed.clone();
            async move {
                if headers
                    .get("authorization")
                    .and_then(|header| header.to_str().ok())
                    != Some("Bearer synthetic_private_identity")
                {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                if count.fetch_add(1, Ordering::SeqCst) == 2 {
                    // The same saved manifest now resolves a different credential.
                    // This simulated host-side change must invalidate the result.
                    fs::write(changed, "QA_MATTERMOST=synthetic_private_changed\n").unwrap();
                }
                Ok(Json(json!({"id":"fixture-owner"})))
            }
        }),
    );
    let service = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let url = format!("http://127.0.0.1:{port}");
    let detail = json!({"url":url,"token":"{env:QA_MATTERMOST}"});
    success(configure(
        &root,
        &[
            "connector",
            "mattermost",
            "--allow-user",
            "fixture-user",
            "--details-stdin",
        ],
        Some(&detail.to_string()),
    ));
    let frozen = fs::read(&path).unwrap();
    assert_eq!(
        read(&path)["agents"][0]["config"]["mattermost"]["token"],
        "{env:QA_MATTERMOST}"
    );
    assert_eq!(requests.load(Ordering::SeqCst), 0, "staging must not probe");
    let run_test = |root: PathBuf| {
        tokio::task::spawn_blocking(move || {
            configure(&root, &["test", "mattermost", "--json"], None)
        })
    };
    let verified = run_test(root.clone()).await.unwrap();
    assert!(verified.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&verified.stdout).unwrap(),
        json!({"source":"saved_manifest","status":"authenticated","readyToEnable":true,"consumerStarted":false})
    );
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    assert_eq!(fs::read(&path).unwrap(), frozen);
    let human_root = root.clone();
    let human =
        tokio::task::spawn_blocking(move || configure(&human_root, &["test", "mattermost"], None))
            .await
            .unwrap();
    assert!(human.status.success());
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(
        text.contains("Saved credential authenticated")
            && text.contains("No consumer or message delivery")
    );
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    let stale = run_test(root.clone()).await.unwrap();
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("saved setup changed"));
    assert_eq!(requests.load(Ordering::SeqCst), 3);
    assert_eq!(fs::read(&path).unwrap(), frozen);
    // Missing host reference is refused before contacting the fixture.
    fs::write(&env_path, "QA_MATTERMOST=\n").unwrap();
    let missing = run_test(root.clone()).await.unwrap();
    assert!(!missing.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&missing.stdout).unwrap(),
        json!({"source":"saved_manifest","status":"missing","readyToEnable":false,"consumerStarted":false})
    );
    assert_eq!(requests.load(Ordering::SeqCst), 3);
    assert_eq!(fs::read(&path).unwrap(), frozen);
    service.abort();
}

#[test]
fn guided_headless_setup_completes_empty_workspace_and_keeps_confirmed_stages_only() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    executable(&root.join("codex"));
    executable(&root.join("pi"));
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    fs::set_permissions(&project, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(project.join(".git")).unwrap();
    assert!(!configure(&root, &["wizard"], None).status.success());
    success(run(
        &root,
        &["workspace", "setup", "--prepare", "--setup-only"],
        None,
    ));
    let path = manifest(&root);
    let initial = fs::read(&path).unwrap();
    const WIZARD: &[&str] = &["workspace", "configure", "wizard"];
    let mut decline = SetupTerminal::start_args(&root, WIZARD, &[]);
    decline.step("Backend ID (blank to finish)", b"pi\n");
    decline.step("Existing reviewed agent directory", b"\n");
    decline.step("Save reviewed backend", b"n\n");
    assert!(decline.finish().success());
    assert_eq!(initial, fs::read(&path).unwrap());
    // Owner code is issued in the fixture's own private controlling terminal;
    // no code enters logs or assertions. Save requires an existing owner record.
    let owner = path.parent().unwrap().join("workspace");
    let mut issuer = SetupTerminal::start_args(
        &root,
        &[
            "workspace",
            "issue-enrollment",
            "--directory",
            owner.to_str().unwrap(),
        ],
        &[],
    );
    assert!(issuer.finish().success());
    let owner_file = owner.join("workspace-owner.json");
    let owner_bytes = fs::read(&owner_file).unwrap();
    let key = fs::read(path.parent().unwrap().join("login-key")).unwrap();

    let mut wizard = SetupTerminal::start_args(&root, WIZARD, &[]);
    wizard.step("Backend ID (blank to finish)", b"pi\n");
    wizard.step("Existing reviewed agent directory", b"\n");
    wizard.step("Save reviewed backend", b"y\n");
    wizard.step("Choose a stage", b"1\n");
    wizard.step("Backend ID (blank skips", b"codex\n");
    wizard.step("Model ID (blank keeps", b"fixture-model\n");
    wizard.step("Reasoning effort ID", b"high\n");
    wizard.step("Save this backend/defaults", b"y\n");
    wizard.step("Choose a stage", b"3\n");
    wizard.step("Directory label", b":enroll\n");
    wizard.step("New directory label", b"project\n");
    wizard.next("Existing canonical absolute directory");
    wizard.answer(format!("{}\n", project.display()).as_bytes());
    wizard.step("Separate reviewed canonical working", b"\n");
    wizard.step("Explicitly confirm use", b"y\n");
    wizard.step("Save this reviewed working directory", b"y\n");
    wizard.step("Choose a stage", b"4\n");
    wizard.step("Connector ID", b"telegram\n");
    wizard.step("Allowed user IDs", b"123\n");
    wizard.next("Bot token (hidden");
    assert!(!wizard.echo_enabled());
    wizard.answer(b"123:synthetic_private_wizard\n");
    wizard.step("Enable this connector", b"n\n");
    wizard.step("Save these settings", b"y\n");
    wizard.step("Choose a stage", b"5\n");
    assert!(wizard.finish().success());
    let transcript = String::from_utf8_lossy(&wizard.transcript);
    assert!(transcript.contains("4 confirmed stage(s) saved"));
    assert!(
        !transcript.contains("synthetic_private_wizard")
            && !transcript.contains("unexpected-launch")
    );
    let current = read(&path);
    let config = &current["agents"][0]["config"];
    assert_eq!(config["acp"]["defaultBackend"], "codex");
    assert_eq!(
        config["acp"]["backends"]["codex"]["sessionDefaults"],
        json!({"model":"fixture-model","reasoningEffort":"high"})
    );
    assert_eq!(config["acp"]["agentHome"], project.to_str().unwrap());
    assert_eq!(config["telegram"]["enabled"], false);
    assert_eq!(config["telegram"]["token"], "123:synthetic_private_wizard");
    assert_eq!(
        fs::read(path.parent().unwrap().join("login-key")).unwrap(),
        key
    );
    assert_eq!(fs::read(owner_file).unwrap(), owner_bytes);

    let frozen = fs::read(&path).unwrap();
    let mut cancel = SetupTerminal::start_args(&root, WIZARD, &[]);
    cancel.step("Choose a stage", b"4\n");
    cancel.step("Connector ID", b"telegram\n");
    cancel.step("Allowed user IDs", b"456\n");
    cancel.next("Bot token (hidden");
    cancel.answer(b"\x04");
    assert!(!cancel.finish().success());
    assert_eq!(fs::read(&path).unwrap(), frozen);
    assert!(String::from_utf8_lossy(&cancel.transcript).contains("0 confirmed stage(s) saved"));

    let mut stale = SetupTerminal::start_args(&root, WIZARD, &[]);
    stale.step("Choose a stage", b"1\n");
    stale.step("Backend ID (blank skips", b"pi\n");
    stale.step("Model ID (blank keeps", b"stale-model\n");
    stale.step("Reasoning effort ID", b"\n");
    stale.next("Save this backend/defaults");
    success(configure(
        &root,
        &["backend", "codex", "--model", "other-reviewed"],
        None,
    ));
    let changed = fs::read(&path).unwrap();
    stale.answer(b"y\n");
    assert!(!stale.finish().success());
    assert!(String::from_utf8_lossy(&stale.transcript).contains("changed while you reviewed"));
    assert_eq!(fs::read(&path).unwrap(), changed);

    // A local .env changed after review likewise cannot publish an edit.
    let mut stale_env = SetupTerminal::start_args(&root, WIZARD, &[]);
    stale_env.step("Choose a stage", b"1\n");
    stale_env.step("Backend ID (blank skips", b"pi\n");
    stale_env.step("Model ID (blank keeps", b"stale-model\n");
    stale_env.step("Reasoning effort ID", b"\n");
    stale_env.next("Save this backend/defaults");
    fs::write(root.join(".env"), "GUIDED_FIXTURE=changed\n").unwrap();
    stale_env.answer(b"y\n");
    assert!(!stale_env.finish().success());
    assert!(String::from_utf8_lossy(&stale_env.transcript).contains("changed while you reviewed"));
    assert_eq!(fs::read(&path).unwrap(), changed);

    // Earlier confirmed stages persist when a later stage is cancelled.
    let mut partial = SetupTerminal::start_args(&root, WIZARD, &[]);
    partial.step("Choose a stage", b"1\n");
    partial.step("Backend ID (blank skips", b"pi\n");
    partial.step("Model ID (blank keeps", b"reviewed-model\n");
    partial.step("Reasoning effort ID", b"\n");
    partial.step("Save this backend/defaults", b"y\n");
    partial.step("Choose a stage", b"4\n");
    let saved = fs::read(&path).unwrap();
    assert_ne!(saved, changed);
    partial.step("Connector ID", b"telegram\n");
    partial.step("Allowed user IDs", b"789\n");
    partial.next("Bot token (hidden");
    partial.answer(b"\x04");
    assert!(!partial.finish().success());
    assert!(String::from_utf8_lossy(&partial.transcript).contains("1 confirmed stage(s) saved"));
    assert_eq!(fs::read(&path).unwrap(), saved);
}

#[test]
fn guided_headless_native_presets_enroll_and_select_without_revealing_destination() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    executable(&root.join("soulsteads-harness"));
    let home = root.join("harness-home");
    let project = root.join("project");
    for dir in [&home, &project] {
        fs::create_dir(dir).unwrap();
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let config = root.join("harness.toml");
    fs::write(&config, format!("[provider]\nbase_url_env = \"HARNESS_BASE_URL\"\nmodel = \"fixture-model\"\napi_key_env = \"QA_KEY\"\n[grants]\nworkspace = {:?}\n", project)).unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    let baseline = "http://127.0.0.1:18899/v1";
    let next = "http://127.0.0.1:19999/v1";
    let env = [
        ("HARNESS_BASE_URL", baseline),
        ("QA_KEY", "synthetic_private_headless"),
    ];
    success(
        command(&root)
            .envs(env)
            .args([
                "workspace",
                "setup",
                "--prepare",
                "--backend",
                "soulsteads",
                "--harness-config",
                config.to_str().unwrap(),
                "--harness-home",
                home.to_str().unwrap(),
            ])
            .output()
            .unwrap(),
    );
    let mut terminal =
        SetupTerminal::start_args(&root, &["workspace", "configure", "wizard"], &env);
    for (id, url, model) in [
        ("baseline", baseline, "fixture-model"),
        ("next", next, "next-model"),
    ] {
        terminal.step("Choose a stage", b"2\n");
        terminal.step("Preset ID, :enroll", b":enroll\n");
        terminal.next("New preset ID");
        terminal.answer(format!("{id}\n").as_bytes());
        terminal.next("Reviewed endpoint URL (hidden");
        assert!(!terminal.echo_enabled());
        terminal.answer(format!("{url}\n").as_bytes());
        terminal.next("Model ID (required)");
        terminal.answer(format!("{model}\n").as_bytes());
        terminal.step("Enroll this reviewed endpoint preset", b"y\n");
    }
    terminal.step("Choose a stage", b"2\n");
    terminal.step("Preset ID, :enroll", b"next\n");
    terminal.step("Select this reviewed preset", b"y\n");
    terminal.step("Choose a stage", b"5\n");
    assert!(terminal.finish().success());
    let transcript = String::from_utf8_lossy(&terminal.transcript);
    assert!(transcript.contains("3 confirmed stage(s) saved"));
    for hidden in [
        baseline,
        next,
        "synthetic_private_headless",
        "unexpected-launch",
    ] {
        assert!(!transcript.contains(hidden));
    }
    let cfg = read(&manifest(&root));
    let native = &cfg["agents"][0]["config"]["acp"]["backends"]["soulsteads"];
    assert_eq!(native["env"]["HARNESS_BASE_URL"], next);
    assert_eq!(native["env"]["QA_KEY"], "{env:QA_KEY}");
    assert_eq!(native["workspaceHarnessProvider"]["selected"], "next");
    assert_eq!(native["sessionDefaults"]["model"], "next-model");
    assert!(fs::read_dir(home).unwrap().next().is_none());
}

#[test]
fn generated_native_headless_setup_is_explicit_pinned_and_secret_free() {
    for wizard_mode in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        executable(&root.join("soulsteads-harness"));
        success(run(
            &root,
            &[
                "workspace",
                "setup",
                "--prepare",
                "--setup-only",
                "--port",
                "19483",
            ],
            None,
        ));
        let path = manifest(&root);
        let initial = fs::read(&path).unwrap();
        let workspace = path.parent().unwrap().join("workspace");
        let mut issuer = SetupTerminal::start_args(
            &root,
            &[
                "workspace",
                "issue-enrollment",
                "--directory",
                workspace.to_str().unwrap(),
            ],
            &[],
        );
        assert!(issuer.finish().success());
        let owner = workspace.join("workspace-owner.json");
        let owner_bytes = fs::read(&owner).unwrap();
        let key = fs::read(path.parent().unwrap().join("login-key")).unwrap();
        let endpoint = "http://127.0.0.1:19999/v1";
        let host_key = "synthetic_private_generated";
        let env = [
            ("HARNESS_BASE_URL", endpoint),
            ("HARNESS_API_KEY", host_key),
        ];
        let native_cli = |vars: &[(&str, &str)], args: &[&str]| {
            let out = command(&root)
                .envs(vars.iter().copied())
                .args(["workspace", "configure"])
                .args(args)
                .output()
                .unwrap();
            let all = [out.stdout.as_slice(), out.stderr.as_slice()].concat();
            for forbidden in [host_key, endpoint, "unexpected-launch"] {
                assert!(!String::from_utf8_lossy(&all).contains(forbidden));
            }
            out
        };
        let base = [
            "native-harness",
            "--protocol",
            "openai-compat",
            "--model",
            "fixture-model",
        ];
        assert!(!native_cli(&[], &base).status.success());
        assert!(
            !native_cli(&[("HARNESS_BASE_URL", "http://example.invalid/v1")], &base)
                .status
                .success()
        );
        let mut wrong = base.to_vec();
        wrong.extend(["--port", "19484"]);
        assert!(!native_cli(&env, &wrong).status.success());
        assert!(
            !native_cli(
                &env,
                &[
                    "native-harness",
                    "--protocol",
                    "openai-responses",
                    "--model",
                    "fixture-model"
                ]
            )
            .status
            .success()
        );
        assert!(
            !native_cli(
                &env,
                &[
                    "native-harness",
                    "--protocol",
                    "openai-compat",
                    "--model",
                    "invalid model"
                ]
            )
            .status
            .success()
        );
        assert_eq!(fs::read(&path).unwrap(), initial);
        assert!(!fs::read_dir(path.parent().unwrap()).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("harness-profile-")
        }));
        const WIZARD: &[&str] = &["workspace", "configure", "wizard"];
        let mut decline = SetupTerminal::start_args(&root, WIZARD, &env);
        decline.step("Backend ID (blank to finish)", b"soulsteads\n");
        decline.step("Native Harness profile:", b"new\n");
        decline.step("Provider protocol", b"openai-compat\n");
        decline.step("Model ID", b"fixture-model\n");
        decline.step("Use the explicit host HARNESS_API_KEY", b"n\n");
        decline.step("Save dedicated reviewed native profile", b"n\n");
        assert!(decline.finish().success());
        assert_eq!(fs::read(&path).unwrap(), initial);

        let kind = if wizard_mode {
            let mut wizard = SetupTerminal::start_args(&root, WIZARD, &env);
            wizard.step("Backend ID (blank to finish)", b"soulsteads\n");
            wizard.step("Native Harness profile:", b"new\n");
            wizard.step("Provider protocol", b"openai-compat\n");
            wizard.step("Model ID", b"fixture-model\n");
            wizard.step("Use the explicit host HARNESS_API_KEY", b"n\n");
            wizard.step("Save dedicated reviewed native profile", b"y\n");
            wizard.step("Choose a stage", b"2\n");
            wizard.next("Reviewed endpoint pinned (not shown)");
            wizard.step("Choose a stage", b"5\n");
            assert!(wizard.finish().success());
            let output = String::from_utf8_lossy(&wizard.transcript);
            assert!(output.contains("1 confirmed stage(s) saved"));
            assert!(
                !output.contains(host_key)
                    && !output.contains(endpoint)
                    && !output.contains("unexpected-launch")
            );
            "openai-compat"
        } else {
            success(native_cli(
                &env,
                &[
                    "native-harness",
                    "--protocol",
                    "openai-responses",
                    "--model",
                    "fixture-model",
                    "--use-host-key",
                ],
            ));
            "openai-responses"
        };
        let frozen = fs::read(&path).unwrap();
        let raw = read(&path);
        assert_eq!(raw["privateWorkspace"]["origin"], "http://127.0.0.1:19483");
        assert_eq!(
            raw["agents"][0]["config"]["acp"]["defaultBackend"],
            "soulsteads"
        );
        let generated = &raw["agents"][0]["config"]["acp"]["backends"]["soulsteads"];
        assert_eq!(generated["sessionDefaults"]["model"], "fixture-model");
        assert_eq!(generated["workspaceHarnessGenerated"]["kind"], kind);
        if wizard_mode {
            assert!(generated["env"].get("HARNESS_API_KEY").is_none());
        } else {
            assert_eq!(generated["env"]["HARNESS_API_KEY"], "{env:HARNESS_API_KEY}");
        }
        let generated_config = Path::new(generated["args"][1].as_str().unwrap());
        let config_text = fs::read_to_string(generated_config).unwrap();
        assert!(
            config_text.contains(endpoint)
                && config_text.contains("fixture-model")
                && !config_text.contains(host_key)
        );
        assert_eq!(
            fs::metadata(generated_config).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!String::from_utf8_lossy(&frozen).contains(host_key));
        assert_eq!(fs::read(&owner).unwrap(), owner_bytes);
        assert_eq!(
            fs::read(path.parent().unwrap().join("login-key")).unwrap(),
            key
        );

        let status = native_cli(&env, &["status", "--json"]);
        assert!(status.status.success());
        let status: Value = serde_json::from_slice(&status.stdout).unwrap();
        let native = status["agent"]["backends"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "soulsteads")
            .unwrap();
        assert_eq!(
            native["generatedNativeProfile"],
            json!({"model":"fixture-model","kind":kind,"credentialConfigured":!wizard_mode,"endpointPinned":true})
        );
        assert_eq!(status["connectionVerified"], false);
        assert!(
            !native_cli(&env, &["backend", "soulsteads", "--model", "other-model"])
                .status
                .success()
        );
        assert!(!native_cli(&env, &["endpoint", "baseline"]).status.success());
        assert!(
            !native_cli(&env, &base).status.success(),
            "Configured Workspace must not be overwritten"
        );
        assert_eq!(fs::read(&path).unwrap(), frozen);
    }
}

#[test]
fn generated_model_correction_requires_explicit_choice_and_preserves_old_profile() {
    use soulsteads_messaging::workspace::setup::complete_generated_harness;
    use std::collections::BTreeMap;

    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    executable(&root.join("soulsteads-harness"));
    success(run(
        &root,
        &[
            "workspace",
            "setup",
            "--prepare",
            "--setup-only",
            "--port",
            "19483",
        ],
        None,
    ));
    let path = manifest(&root);
    let workspace = path.parent().unwrap().join("workspace");
    let mut owner = SetupTerminal::start_args(
        &root,
        &[
            "workspace",
            "issue-enrollment",
            "--directory",
            workspace.to_str().unwrap(),
        ],
        &[],
    );
    assert!(owner.finish().success());

    let endpoint = "http://127.0.0.1:19999/v1";
    let key = "synthetic_private_replacement_host_key";
    let launcher_path = format!("{}:/usr/bin:/bin", root.display());
    let environment = BTreeMap::from([
        ("HOME".to_owned(), root.to_str().unwrap().to_owned()),
        ("PATH".to_owned(), launcher_path),
        ("HARNESS_BASE_URL".to_owned(), endpoint.to_owned()),
        ("HARNESS_API_KEY".to_owned(), key.to_owned()),
    ]);
    let env = [("HARNESS_BASE_URL", endpoint), ("HARNESS_API_KEY", key)];
    let correction = |vars: &[(&str, &str)], args: &[&str]| {
        let output = command(&root)
            .envs(vars.iter().copied())
            .args(["workspace", "configure"])
            .args(args)
            .output()
            .unwrap();
        let all = [output.stdout.as_slice(), output.stderr.as_slice()].concat();
        let all = String::from_utf8_lossy(&all);
        assert!(
            !all.contains(key) && !all.contains(endpoint) && !all.contains("unexpected-launch")
        );
        output
    };
    let setup_only = fs::read(&path).unwrap();
    let no_key = [
        "model",
        "--protocol",
        "openai-compat",
        "--model",
        "new-model",
        "--no-key",
        "--confirm",
    ];
    assert!(!correction(&env, &no_key).status.success());
    assert_eq!(fs::read(&path).unwrap(), setup_only);
    complete_generated_harness(
        path.parent().unwrap(),
        Some(19483),
        "openai-compat",
        "wrong-model",
        true,
        environment,
    )
    .unwrap();
    let original = fs::read(&path).unwrap();
    let raw = read(&path);
    let old = &raw["agents"][0]["config"]["acp"]["backends"]["soulsteads"];
    let old_config = PathBuf::from(old["args"][1].as_str().unwrap());
    let old_home = PathBuf::from(old["args"][3].as_str().unwrap());
    let old_toml = fs::read(&old_config).unwrap();
    let old_marker = old_home.join("fixture-history-marker");
    fs::write(&old_marker, b"retained old native state").unwrap();
    let owner = workspace.join("workspace-owner.json");
    let owner_bytes = fs::read(&owner).unwrap();

    for args in [
        &[
            "model",
            "--protocol",
            "openai-compat",
            "--model",
            "new-model",
            "--no-key",
        ][..],
        &[
            "model",
            "--protocol",
            "openai-compat",
            "--model",
            "new-model",
            "--confirm",
        ][..],
        &[
            "model",
            "--protocol",
            "openai-compat",
            "--model",
            "new-model",
            "--host-key",
            "--no-key",
            "--confirm",
        ][..],
        &[
            "model",
            "--protocol",
            "unsupported",
            "--model",
            "new-model",
            "--no-key",
            "--confirm",
        ][..],
        &[
            "model",
            "--protocol",
            "openai-responses",
            "--model",
            "new-model",
            "--no-key",
            "--confirm",
        ][..],
    ] {
        assert!(!correction(&env, args).status.success());
        assert_eq!(fs::read(&path).unwrap(), original);
    }
    let mut wrong_agent = vec!["--agent", "other"];
    wrong_agent.extend(no_key);
    assert!(!correction(&env, &wrong_agent).status.success());
    assert!(
        !correction(
            &[("HARNESS_BASE_URL", endpoint)],
            &[
                "model",
                "--protocol",
                "openai-compat",
                "--model",
                "new-model",
                "--host-key",
                "--confirm",
            ]
        )
        .status
        .success()
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    let other = [
        ("HARNESS_BASE_URL", "http://127.0.0.1:19998/v1"),
        ("HARNESS_API_KEY", key),
    ];
    assert!(!correction(&other, &no_key).status.success());
    assert_eq!(fs::read(&path).unwrap(), original);
    let status = correction(&env, &["status", "--json"]);
    assert!(status.status.success());
    let status: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(status["generatedModelReplacementSupported"], true);
    assert_eq!(status["connectionVerified"], false);
    assert_eq!(
        status["readiness"],
        json!({"defaultModel":"saved","modelReply":"not_checked_offline","externalConnectorsEnabled":false,"generatedModelConfigured":true})
    );
    let said = correction(&env, &["status"]);
    assert!(said.status.success());
    let text = String::from_utf8_lossy(&said.stdout);
    assert!(
        text.contains("Default model: saved; actual model reply not checked offline")
            && text.contains("get a real reply in Private Workspace")
    );
    const WIZARD: &[&str] = &["workspace", "configure", "wizard"];
    let mut decline = SetupTerminal::start_args(&root, WIZARD, &env);
    decline.step("Choose a stage", b"6\n");
    decline.step("Provider protocol", b"openai-compat\n");
    decline.step("Model ID", b"corrected-model\n");
    decline.step("Model authentication", b"no-key\n");
    decline.step("Save corrected model", b"n\n");
    decline.step("Choose a stage", b"5\n");
    assert!(decline.finish().success());
    assert!(
        String::from_utf8_lossy(&decline.transcript)
            .contains("get a real reply in Private Workspace")
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    let mut wizard = SetupTerminal::start_args(&root, WIZARD, &env);
    wizard.step("Choose a stage", b"6\n");
    wizard.step("Provider protocol", b"openai-compat\n");
    wizard.step("Model ID", b"corrected-model\n");
    wizard.step("Model authentication", b"no-key\n");
    wizard.step("Save corrected model", b"y\n");
    wizard.step("Choose a stage", b"5\n");
    assert!(wizard.finish().success());
    let transcript = String::from_utf8_lossy(&wizard.transcript);
    assert!(
        transcript.contains("Previous chat and profile retained")
            && transcript.contains("1 confirmed stage(s) saved")
    );
    assert!(
        !transcript.contains(key)
            && !transcript.contains(endpoint)
            && !transcript.contains("unexpected-launch")
    );

    let corrected = read(&path);
    let new_profile = &corrected["agents"][0]["config"]["acp"]["backends"]["soulsteads"];
    assert_ne!(new_profile["args"], old["args"]);
    assert_eq!(new_profile["sessionDefaults"]["model"], "corrected-model");
    assert!(new_profile["env"].get("HARNESS_API_KEY").is_none());
    assert_eq!(fs::read(&old_config).unwrap(), old_toml);
    assert_eq!(fs::read(&old_marker).unwrap(), b"retained old native state");
    assert_eq!(fs::read(&owner).unwrap(), owner_bytes);
    assert_eq!(
        corrected["privateWorkspace"]["backendChoices"],
        json!({"local":["soulsteads"]})
    );

    let new_config = PathBuf::from(new_profile["args"][1].as_str().unwrap());
    let new_toml = fs::read(&new_config).unwrap();
    let result = correction(
        &env,
        &[
            "model",
            "--protocol",
            "openai-responses",
            "--model",
            "scripted-model",
            "--host-key",
            "--confirm",
        ],
    );
    assert!(result.status.success());
    let output = String::from_utf8_lossy(&result.stdout);
    assert!(output.contains("Restart Messaging separately") && output.contains("start a new chat"));
    let saved = fs::read(&path).unwrap();
    assert!(!String::from_utf8_lossy(&saved).contains(key));
    let saved: Value = serde_json::from_slice(&saved).unwrap();
    let replaced = &saved["agents"][0]["config"]["acp"]["backends"]["soulsteads"];
    assert_ne!(new_profile["args"], replaced["args"]);
    assert_eq!(replaced["sessionDefaults"]["model"], "scripted-model");
    assert_eq!(replaced["env"]["HARNESS_API_KEY"], "{env:HARNESS_API_KEY}");
    assert_eq!(fs::read(old_config).unwrap(), old_toml);
    assert_eq!(fs::read(old_marker).unwrap(), b"retained old native state");
    assert_eq!(fs::read(new_config).unwrap(), new_toml);
    assert_eq!(fs::read(owner).unwrap(), owner_bytes);

    // A saved disabled connector is not proof of authentication (and does
    // not make the generated profile ineligible). Never start that synthetic
    // connector; test the explicit enable transaction and host-managed hint.
    let mut stage = SetupTerminal::start_args(&root, WIZARD, &env);
    stage.step("Choose a stage", b"4\n");
    stage.step("Connector ID", b"discord\n");
    stage.step("Allowed user IDs", b"123456789\n");
    stage.step("Bot token (hidden", b"synthetic_private_chat_credential\n");
    stage.step("Enable this connector", b"n\n");
    stage.step("Save these settings", b"y\n");
    stage.step("Choose a stage", b"5\n");
    assert!(stage.finish().success());
    let output = String::from_utf8_lossy(&stage.transcript);
    assert!(output.contains("get a real reply in Private Workspace"));
    assert!(!output.contains("synthetic_private_chat_credential"));
    let disabled = correction(&env, &["status", "--json"]);
    assert!(disabled.status.success());
    assert!(
        !String::from_utf8_lossy(&disabled.stdout).contains("synthetic_private_chat_credential")
    );
    let disabled: Value = serde_json::from_slice(&disabled.stdout).unwrap();
    assert_eq!(disabled["generatedModelReplacementSupported"], true);
    assert_eq!(disabled["readiness"]["externalConnectorsEnabled"], false);
    let enabled = correction(&env, &["connector", "discord", "--enable"]);
    assert!(enabled.status.success());
    assert!(
        String::from_utf8_lossy(&enabled.stdout).contains("get a real reply in Private Workspace")
    );
    let enabled_bytes = fs::read(&path).unwrap();
    let after = correction(&env, &["status", "--json"]);
    assert!(after.status.success());
    let after: Value = serde_json::from_slice(&after.stdout).unwrap();
    assert_eq!(after["readiness"]["externalConnectorsEnabled"], true);
    assert_eq!(after["readiness"]["modelReply"], "not_checked_offline");
    assert_eq!(after["readiness"]["generatedModelConfigured"], true);
    assert!(after.get("generatedModelReplacementSupported").is_none());
    let discord = after["agent"]["connectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "discord")
        .unwrap();
    assert_eq!(discord["credentialConfigured"], true);
    assert_eq!(discord["connectionVerified"], false);
    let text = correction(&env, &["status"]);
    assert!(text.status.success());
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains(
        "Generated model correction is host managed while an external connector is enabled"
    ));
    assert!(text.contains("credentials configured; authentication not checked offline"));
    assert!(!text.contains("synthetic_private_chat_credential"));
    let refusal = correction(&env, &no_key);
    assert!(!refusal.status.success());
    assert!(
        String::from_utf8_lossy(&refusal.stderr)
            .contains("Generated model correction is host managed")
    );
    assert_eq!(fs::read(&path).unwrap(), enabled_bytes);
    let mut review = SetupTerminal::start_args(&root, WIZARD, &env);
    review.step("Choose a stage", b"5\n");
    assert!(review.finish().success());
    let output = String::from_utf8_lossy(&review.transcript);
    assert!(output.contains("Generated model correction is host managed"));
    assert!(!output.contains("6. Correct generated"));
}
