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
    assert!(fs::read_dir(home).unwrap().next().is_none());
}
