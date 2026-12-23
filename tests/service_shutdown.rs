#![cfg(unix)]
use serde_json::json;
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = unsafe { libc::kill(self.0.id() as i32, libc::SIGKILL) };
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn sigterm_gracefully_stops_serve_and_reaps_owned_acp_child() {
    let directory = tempfile::tempdir().unwrap();
    let child_pid = directory.path().join("owned-child.pid");
    let root = directory.path().canonicalize().unwrap();
    let state = root.join("agents");
    let workspace = root.join("workspace");
    for path in [&state, &state.join("shutdown"), &workspace] {
        fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    let config = root.join("gateway.json");
    const OWNER: &str = "fixture-owner";
    const ORIGIN: &str = "https://workspace.example.org";
    fs::write(&config, json!({
        "stateDir":state,
        "agents":[{"id":"shutdown","config":{"rateLimitSeconds":0,
            "acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],"env":{"ACP_FIXTURE_CHILD_PID":child_pid}}
        }}],
        "privateWorkspace":{"directory":workspace,"owner":OWNER,"origin":ORIGIN,"agents":["shutdown"]}
    }).to_string()).unwrap();
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_soulsteads-messaging"))
            .args(["--serve", "--config", config.to_str().unwrap()])
            .current_dir(directory.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let client = reqwest::Client::builder()
        .unix_socket(workspace.join("workspace.sock"))
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match client.get("http://workspace.example.org/api/workspace")
            .header("X-Workspace-User", OWNER)
            .send().await
        {
            Ok(response) => {
                assert_eq!(response.status(), reqwest::StatusCode::OK);
                break;
            }
            Err(_) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(error) => panic!("serve did not accept owner Workspace requests: {error}"),
        }
    }
    let accepted = client.post("http://workspace.example.org/api/agents/shutdown/chat/turns")
        .header("X-Workspace-User", OWNER)
        .header("Origin", ORIGIN)
        .json(&json!({"text":"shutdown probe","revision":0}))
        .send().await.unwrap();
    assert_eq!(accepted.status(), reqwest::StatusCode::ACCEPTED);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !child_pid.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        child_pid.exists(),
        "real serve request must start the configured ACP process"
    );
    let owned_pid: i32 = std::fs::read_to_string(&child_pid)
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(owned_pid, std::process::id() as i32);
    assert_eq!(
        unsafe { libc::kill(server.0.id() as i32, libc::SIGTERM) },
        0
    );
    let deadline = Instant::now() + Duration::from_secs(7);
    let status = loop {
        if let Some(status) = server.0.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            panic!("SIGTERM did not complete bounded graceful shutdown");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(
        status.code(),
        Some(0),
        "SIGTERM should be a successful service stop"
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while unsafe { libc::kill(owned_pid, 0) } == 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_ne!(
        unsafe { libc::kill(owned_pid, 0) },
        0,
        "Bridge shutdown must clean up its owned ACP child"
    );
}
