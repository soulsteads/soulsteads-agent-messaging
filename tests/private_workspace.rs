#![cfg(unix)]

use reqwest::{Client, Method, Response, StatusCode};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::Duration,
};

const OWNER: &str = "fixture-owner";
const ORIGIN: &str = "https://workspace.example.org";
const RESEARCH_CHAT: &str = "/api/agents/research/chat";
const RESEARCH_TURNS: &str = "/api/agents/research/chat/turns";
const BINARY: &str = env!("CARGO_BIN_EXE_soulsteads-messaging");

struct Fixture {
    root: tempfile::TempDir,
    config: PathBuf,
    dir: PathBuf,
    manifest: Value,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let canonical = root.path().canonicalize().unwrap();
        let state = canonical.join("agents");
        let dir = canonical.join("workspace");
        for path in [&state, &state.join("research"), &state.join("build"), &dir] {
            fs::DirBuilder::new().mode(0o700).create(path).unwrap();
        }
        let agent = json!({
            "rateLimitSeconds":0,
            "acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":["--echo-prompt"]},
        });
        let manifest = json!({
            "stateDir":state,
            "agents":[{"id":"research","config":agent}],
            "privateWorkspace":{"directory":dir,"owner":OWNER,"origin":ORIGIN,"agents":["research"]},
        });
        let config = canonical.join("gateway.json");
        fs::write(&config, manifest.to_string()).unwrap();
        Self {
            root,
            config,
            dir,
            manifest,
        }
    }

    fn command(&self, mode: &str) -> Command {
        let mut command = Command::new(BINARY);
        command
            .current_dir(self.root.path())
            .env_clear()
            .args([mode, "--config"])
            .arg(&self.config);
        command
    }

    fn check(&self) -> std::process::Output {
        self.command("--check-config").output().unwrap()
    }

    async fn start(&self) -> (Service, Client) {
        let socket = self.dir.join("workspace.sock");
        let mut service = Service(
            self.command("--serve")
                .stdout(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let client = Client::builder()
            .unix_socket(socket.clone())
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        for _ in 0..200 {
            assert!(
                service.0.try_wait().unwrap().is_none(),
                "workspace process stopped before readiness"
            );
            if let Ok(response) = call(
                &client,
                Method::GET,
                "/api/workspace",
                Some(OWNER),
                None,
                None,
            )
            .await
            {
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(
                    fs::metadata(socket).unwrap().permissions().mode() & 0o777,
                    0o600
                );
                return (service, client);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("workspace did not start");
    }
}

#[test]
fn connector_setup_cli_reads_locked_manifest_without_disclosing_credentials() {
    let mut f = Fixture::new();
    fs::set_permissions(f.root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    f.manifest["agents"][0]["config"]["slack"] = json!({
        "enabled":false,"botToken":"fixture-credential-marker","appToken":"{env:MISSING_APP}"
    });
    let config = serde_json::to_vec(&f.manifest).unwrap();
    fs::write(&f.config, &config).unwrap();
    fs::set_permissions(&f.config, fs::Permissions::from_mode(0o600)).unwrap();
    // The live configuration editor owns this directory's writer lock.
    let writer = fs::File::open(f.config.parent().unwrap()).unwrap();
    writer.try_lock().unwrap();
    let output = Command::new(BINARY)
        .current_dir(f.root.path())
        .env_clear()
        .args(["workspace", "connectors", "--json", "--config"])
        .arg(&f.config)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let saved: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(saved["source"], "saved_manifest");
    assert_eq!(saved["connectionVerified"], false);
    assert_eq!(saved["liveApplySupported"], false);
    let rows = saved["agents"][0]["connectors"].as_array().unwrap();
    let slack = rows.iter().find(|row| row["id"] == "slack").unwrap();
    assert_eq!(
        slack["credentialRequirements"],
        json!([
            {"key":"botToken","label":"Bot token","configured":true},
            {"key":"appToken","label":"App-level token","configured":false}
        ])
    );
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(!output.contains("fixture-credential-marker"));
    assert!(!output.contains("MISSING_APP"));
    assert!(!output.contains(f.root.path().to_str().unwrap()));
    assert_eq!(fs::read(&f.config).unwrap(), config);
}

#[test]
fn telegram_test_cli_without_saved_token_never_starts_consumer() {
    let f = Fixture::new();
    fs::set_permissions(f.root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let id = f.manifest["agents"][0]["id"].as_str().unwrap();
    let config = serde_json::to_vec(&f.manifest).unwrap();
    fs::write(&f.config, &config).unwrap();
    fs::set_permissions(&f.config, fs::Permissions::from_mode(0o600)).unwrap();
    let writer = fs::File::open(f.config.parent().unwrap()).unwrap();
    writer.try_lock().unwrap();
    let output = Command::new(BINARY)
        .current_dir(f.root.path())
        .env_clear()
        .args([
            "workspace",
            "test-telegram",
            "--agent",
            id,
            "--json",
            "--config",
        ])
        .arg(&f.config)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let status: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        status,
        json!({"source":"saved_manifest","status":"missing_credential","consumerStarted":false})
    );
    assert_eq!(fs::read(&f.config).unwrap(), config);
}

struct Service(Child);
impl Service {
    async fn stop(self) {
        let exit = self.stop_status().await;
        assert!(exit.success(), "{exit}");
    }

    async fn stop_status(mut self) -> ExitStatus {
        // SAFETY: this PID belongs to the started, unreaped fixture child.
        assert_eq!(unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) }, 0);
        for _ in 0..200 {
            if let Some(exit) = self.0.try_wait().unwrap() {
                return exit;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("workspace failed to stop");
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

async fn call(
    client: &Client,
    method: Method,
    path: &str,
    owner: Option<&str>,
    origin: Option<&str>,
    data: Option<Value>,
) -> reqwest::Result<Response> {
    let mut request = client.request(method, format!("http://workspace.example.org{path}"));
    if let Some(owner) = owner {
        request = request.header("X-Workspace-User", owner);
    }
    if let Some(origin) = origin {
        request = request.header("Origin", origin);
    }
    if let Some(data) = data {
        request = request.json(&data);
    }
    request.send().await
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_new_home_approval_cannot_replace_the_existing_chat_link() {
    const PREVIEW: &str = "/api/agents/research/home";
    let mut fixture = Fixture::new();
    let root = fixture.root.path().canonicalize().unwrap();
    let project = root.join("project");
    let home = root.join("reviewer");
    let account = root.join("linked-codex");
    let source = root.join("home-source");
    for path in [&project, &account, &source] {
        fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    }
    let old_review = "a".repeat(64);
    let new_review = "b".repeat(64);
    let install_preview = |review: &str| {
        let report = json!({
            "status": "native-launch-preview", "profile": "default", "skills": [],
            "link": {
                "launch_mode": "app-server-stdio", "account": "explicit-private-native-codex-chatgpt-sign-in",
                "model": "fixture-model", "restriction": "high", "native_permission_profile": "soulsteads-linked-high",
                "approvals": "native-no-escalation", "filesystem": {"workspace": project, "workspace_access": "read", "shell_network": false},
                "source_identity": "c".repeat(64), "selection_digest": "d".repeat(64),
                "review_id": review, "blocking_capabilities": [],
            }
        });
        fs::write(
            &home,
            format!("#!/bin/sh\n/bin/cat <<'REVIEW'\n{report}\nREVIEW\n"),
        )
        .unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    };
    fixture.manifest["agents"][0] = json!({
        "id": "research", "config": {"acp": {"defaultBackend": "codex", "agentHome": project}},
        "homeLink": {
            "owner": OWNER, "label": "Reviewer", "accountLabel": "Approved account", "executable": home,
            "name": "reviewer", "source": source, "profile": "default", "codexHome": account,
            "model": "fixture-model", "restriction": "high", "reviewId": old_review,
        }
    });
    install_preview(&old_review);
    fs::write(&fixture.config, fixture.manifest.to_string()).unwrap();

    let get = |client: Client, path| async move {
        call(&client, Method::GET, path, Some(OWNER), None, None)
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let put = |client: Client, data: Value| async move {
        call(
            &client,
            Method::PUT,
            PREVIEW,
            Some(OWNER),
            Some(ORIGIN),
            Some(data),
        )
        .await
        .unwrap()
    };
    let (service, client) = fixture.start().await;
    let preview = get(client.clone(), PREVIEW).await;
    assert_eq!(preview["action"], "link");
    assert_eq!(
        put(
            client.clone(),
            json!({"conversation":null,"revision":0,"token":preview["token"]})
        )
        .await
        .status(),
        StatusCode::NO_CONTENT
    );
    let original = get(client, RESEARCH_CHAT).await;
    assert_eq!(original["executionContext"]["homeLinkActive"], true);
    service.stop().await;

    install_preview(&new_review);
    fixture.manifest["agents"][0]["homeLink"]["reviewId"] = new_review.clone().into();
    fs::write(&fixture.config, fixture.manifest.to_string()).unwrap();
    let (service, client) = fixture.start().await;
    let changed = get(client.clone(), PREVIEW).await;
    assert_eq!(changed["approved"], true);
    assert!(changed["action"].is_null() && changed["token"].is_null());
    assert_eq!(changed["remedy"], "separate-agent");
    assert!(
        changed["message"]
            .as_str()
            .unwrap()
            .contains("different Home approval")
    );

    let state = get(client, RESEARCH_CHAT).await;
    assert_eq!(state["id"], original["id"]);
    assert_eq!(state["revision"], original["revision"]);
    assert_eq!(state["executionContext"]["homeLinkActive"], true);
    assert_eq!(state["executionContext"]["homeLink"], "review-needed");
    service.stop().await;
}

#[tokio::test]
async fn workspace_bounds_attachments_before_reserving_an_acp_turn() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    fn png_attachment(width: u32, height: u32) -> (usize, Value) {
        let mut random = 17u32;
        let pixels: Vec<u8> = (0..width * height * 3)
            .map(|_| {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                random as u8
            })
            .collect();
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&pixels, width, height, ExtendedColorType::Rgb8)
            .unwrap();
        (
            png.len(),
            json!({"mimeType":"image/png","data":STANDARD.encode(png)}),
        )
    }

    let mut f = Fixture::new();
    f.manifest["agents"][0]["config"]["web"]["attachments"] = json!({
        "enabled":true, "allowedMimeTypes":["image/png"],
        "maxFileBytes":5242880, "maxFilesPerMessage":4,
    });
    fs::write(&f.config, f.manifest.to_string()).unwrap();
    let (service, client) = f.start().await;
    let options: Value = call(
        &client,
        Method::GET,
        "/api/workspace",
        Some(OWNER),
        None,
        None,
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    let images = &options["agentOptions"]["research"]["images"];
    let budget = images["maxTotalBytes"].as_u64().unwrap() as usize;
    assert_eq!(images["maxBytes"], budget);
    assert!(budget < 1_600_000);
    let (small_bytes, small) = png_attachment(640, 480);
    let (large_bytes, large) = png_attachment(900, 700);
    assert!(small_bytes < budget && small_bytes * 2 > budget && large_bytes > budget);
    for (attachments, reason) in [
        (vec![large], "per-image"),
        (vec![small.clone(), small.clone()], "combined"),
    ] {
        let response = call(
            &client,
            Method::POST,
            RESEARCH_TURNS,
            Some(OWNER),
            Some(ORIGIN),
            Some(json!({"text":"Image draft", "revision":0, "images":attachments})),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            response
                .text()
                .await
                .unwrap()
                .contains(&format!("{reason} attachment budget"))
        );
        let detail: Value = call(&client, Method::GET, RESEARCH_CHAT, Some(OWNER), None, None)
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(detail["revision"], 0);
        assert!(detail["id"].is_null() && detail["turns"].as_array().unwrap().is_empty());
        assert_eq!(detail["imageLimits"], images.clone());
    }
    let accepted = call(
        &client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"text":"Image draft", "revision":0, "images":[small]})),
    )
    .await
    .unwrap();
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    let detail = wait_for_detail(&client, RESEARCH_CHAT, |doc| {
        doc["turns"][0]["state"] == "completed"
    })
    .await;
    assert_eq!(detail["turns"][0]["attachments"], 1);
    assert!(
        detail["turns"][0]["reply"]
            .as_str()
            .unwrap()
            .starts_with("Image draft")
    );
    service.stop().await;
}

#[tokio::test]
async fn full_legacy_journal_migrates_and_keeps_growing_with_paged_history() {
    let f = Fixture::new();
    let conversation = uuid::Uuid::new_v4();
    let ids: Vec<_> = (0..128).map(|_| uuid::Uuid::new_v4()).collect();
    let turns: Vec<_> = ids.iter().enumerate().map(|(n, id)| json!({
        "id": id, "conversation": conversation, "state": "completed",
        "text": format!("Saved {n}"), "attachments": 0, "reply": "Saved reply", "reply_truncated": false,
    })).collect();
    let legacy = serde_json::to_vec(&json!({"version": 1, "owner": OWNER,
        "settings": {"revision": 4, "defaultAgent": "research", "showLiveProgress": false},
        "conversations": [{"id": conversation, "agent": "research", "title": "Saved chat",
            "archived": false, "revision": 129}], "turns": turns}))
    .unwrap();
    let path = f.dir.join("workspace.json");
    fs::write(&path, &legacy).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let (service, client) = f.start().await;
    let initial = wait_for_detail(&client, RESEARCH_CHAT, |_| true).await;
    assert_eq!(initial["id"], json!(conversation));
    let sent = call(
        &client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"revision":129,"text":"No workspace-wide turn quota"})),
    )
    .await
    .unwrap();
    assert_eq!(
        sent.status(),
        StatusCode::ACCEPTED,
        "a full legacy journal blocked a new send"
    );
    let new_turn: Value = sent.json().await.unwrap();
    assert_eq!(new_turn["conversation"], json!(conversation));
    wait_for_detail(&client, RESEARCH_CHAT, |row| {
        row["turns"]
            .as_array()
            .unwrap()
            .last()
            .is_some_and(|last| last["state"] == "completed")
    })
    .await;
    let cursor = initial["before"]
        .as_str()
        .expect("latest page should have older turns");
    for (owner, id, before, expected) in [
        (
            "other-owner",
            conversation,
            cursor.to_owned(),
            StatusCode::FORBIDDEN,
        ),
        (
            OWNER,
            uuid::Uuid::new_v4(),
            cursor.to_owned(),
            StatusCode::NOT_FOUND,
        ),
        (
            OWNER,
            conversation,
            uuid::Uuid::new_v4().to_string(),
            StatusCode::NOT_FOUND,
        ),
        (
            OWNER,
            conversation,
            "incomplete".to_owned(),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let route = format!("/api/conversations/{id}/turns?before={before}");
        assert_eq!(
            call(&client, Method::GET, &route, Some(owner), None, None)
                .await
                .unwrap()
                .status(),
            expected
        );
    }
    let mut cursor = Some(cursor.to_owned());
    let mut all = initial["turns"].as_array().unwrap().clone();
    assert!(
        cursor.is_some() && all.len() < ids.len(),
        "opening read the whole transcript"
    );
    while let Some(before) = cursor {
        let route = format!("/api/conversations/{conversation}/turns?before={before}");
        let page: Value = call(&client, Method::GET, &route, Some(OWNER), None, None)
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        cursor = page["before"].as_str().map(str::to_owned);
        let older = page["turns"].as_array().unwrap();
        assert!(!older.is_empty() && all.len() + older.len() <= ids.len());
        all.splice(0..0, older.iter().cloned());
    }
    assert_eq!(
        all.iter()
            .map(|turn| turn["id"].clone())
            .collect::<Vec<_>>(),
        ids.iter().map(|id| json!(id)).collect::<Vec<_>>()
    );
    let backup = f.dir.join("workspace-v1.json");
    assert_eq!(fs::read(&backup).unwrap(), legacy);
    assert_eq!(
        fs::metadata(backup).unwrap().permissions().mode() & 0o777,
        0o600
    );
    service.stop().await;
    let (restarted, client) = f.start().await;
    let row = wait_for_detail(&client, RESEARCH_CHAT, |_| true).await;
    assert_eq!(
        row["turns"].as_array().unwrap().last().unwrap()["id"],
        new_turn["id"]
    );
    restarted.stop().await;
}

#[test]
fn migration_never_opens_empty_history_or_overwrites_a_conflicting_backup() {
    for legacy_present in [false, true] {
        let f = Fixture::new();
        let active = f.dir.join("workspace.json");
        let backup = f.dir.join("workspace-v1.json");
        let owner_fixture = |revision| {
            serde_json::to_vec(&json!({"version":1,"owner":OWNER,
            "settings":{"revision":revision,"defaultAgent":null,"showLiveProgress":true},
            "conversations":[],"turns":[]}))
            .unwrap()
        };
        let saved = owner_fixture(1);
        let input = owner_fixture(2);
        fs::write(&backup, &saved).unwrap();
        fs::set_permissions(&backup, fs::Permissions::from_mode(0o600)).unwrap();
        if legacy_present {
            fs::write(&active, &input).unwrap();
            fs::set_permissions(&active, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let refused = f.command("--serve").output().unwrap();
        assert!(
            !refused.status.success(),
            "startup silently selected or overwrote history"
        );
        assert_eq!(fs::read(&backup).unwrap(), saved);
        if legacy_present {
            assert_eq!(fs::read(&active).unwrap(), input);
        } else {
            assert!(!active.exists());
        }
        assert!(!f.dir.join("workspace.sock").exists());
    }
}

#[tokio::test]
async fn direct_chat_is_lazy_and_has_one_backend_owned_thread_per_agent() {
    let f = Fixture::new();
    let (service, client) = f.start().await;
    let chat = "/api/agents/research/chat";
    let turns = "/api/agents/research/chat/turns";
    let journal = fs::read(f.dir.join("workspace.json")).unwrap();
    let initial = call(&client, Method::GET, chat, Some(OWNER), None, None)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(initial["agent"], "research");
    assert_eq!(initial["revision"], 0);
    assert!(initial["id"].is_null());
    assert_eq!(journal, fs::read(f.dir.join("workspace.json")).unwrap());
    for (path, owner, origin, expected) in [
        (turns, "other-owner", ORIGIN, StatusCode::FORBIDDEN),
        (
            turns,
            OWNER,
            "https://other.example.org",
            StatusCode::FORBIDDEN,
        ),
        (
            "/api/agents/build/chat/turns",
            OWNER,
            ORIGIN,
            StatusCode::NOT_FOUND,
        ),
    ] {
        let response = call(
            &client,
            Method::POST,
            path,
            Some(owner),
            Some(origin),
            Some(json!({"revision":0,"text":"not admitted"})),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), expected);
    }
    let invalid = call(
        &client,
        Method::POST,
        turns,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"revision":0,"text":" "})),
    )
    .await
    .unwrap();
    assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(journal, fs::read(f.dir.join("workspace.json")).unwrap());
    let first = || {
        call(
            &client,
            Method::POST,
            turns,
            Some(OWNER),
            Some(ORIGIN),
            Some(json!({"revision":0,"text":"first direct message"})),
        )
    };
    let (a, b) = tokio::join!(first(), first());
    let mut statuses = [a.unwrap().status(), b.unwrap().status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::ACCEPTED, StatusCode::CONFLICT]);
    let saved = wait_for_detail(&client, chat, |row| row["turns"][0]["state"] == "completed").await;
    assert_eq!(saved["turns"].as_array().unwrap().len(), 1);
    assert!(
        saved["turns"][0]["reply"]
            .as_str()
            .unwrap()
            .starts_with("first direct message via ")
    );
    service.stop().await;
    let (service, client) = f.start().await;
    let restored =
        wait_for_detail(&client, chat, |row| row["turns"][0]["state"] == "completed").await;
    assert_eq!(restored["id"], saved["id"]);
    assert_eq!(restored["turns"], saved["turns"]);
    service.stop().await;
}

#[tokio::test]
async fn direct_chat_preserves_the_newest_unarchived_binding_and_earlier_history() {
    let f = Fixture::new();
    let [older, selected, archived, outside] =
        std::array::from_fn::<_, 4, _>(|_| uuid::Uuid::new_v4());
    let rows: Vec<_> = [(older, "research", false), (selected, "research", false),
        (archived, "research", true), (outside, "build", false)]
        .into_iter().map(|(id, agent, archived)| json!({"id":id,"agent":agent,"archived":archived,
            "title":"Legacy chat","revision":2,"creation":{"request":uuid::Uuid::new_v4(),"title":"Seed chat"}})).collect();
    let path = f.dir.join("workspace.json");
    let bytes = serde_json::to_vec(&json!({"version":1,"owner":OWNER,"conversations":rows,
        "settings":{"revision":1,"defaultAgent":null,"showLiveProgress":true},"turns":[]}))
    .unwrap();
    fs::write(&path, &bytes).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let (service, client) = f.start().await;
    let after_upgrade = fs::read(&path).unwrap();
    assert_eq!(fs::read(f.dir.join("workspace-v1.json")).unwrap(), bytes);
    let chat = wait_for_detail(&client, RESEARCH_CHAT, |_| true).await;
    assert_eq!(chat["id"], json!(selected));
    let history: Vec<Value> = call(
        &client,
        Method::GET,
        "/api/conversations",
        Some(OWNER),
        None,
        None,
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(
        history
            .iter()
            .map(|row| row["id"].clone())
            .collect::<Vec<_>>(),
        [json!(archived), json!(older)]
    );
    for (method, route, data, expected) in [
        (
            Method::GET,
            format!("/api/conversations/{older}"),
            None,
            StatusCode::OK,
        ),
        (
            Method::GET,
            format!("/api/conversations/{outside}"),
            None,
            StatusCode::NOT_FOUND,
        ),
        (
            Method::POST,
            "/api/conversations".into(),
            Some(json!({"agent":"research","title":"Extra"})),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            Method::PATCH,
            format!("/api/conversations/{selected}"),
            Some(json!({"revision":2,"title":"Legacy chat","archived":true})),
            StatusCode::METHOD_NOT_ALLOWED,
        ),
        (
            Method::POST,
            format!("/api/conversations/{older}/turns"),
            Some(json!({"revision":2,"text":"Old chat"})),
            StatusCode::NOT_FOUND,
        ),
    ] {
        assert_eq!(
            call(&client, method, &route, Some(OWNER), Some(ORIGIN), data)
                .await
                .unwrap()
                .status(),
            expected
        );
    }
    assert_eq!(
        fs::read(&path).unwrap(),
        after_upgrade,
        "reads and stale clients must not rewrite history"
    );
    let turn: Value = call(
        &client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"revision":chat["revision"],"text":"Continue the direct chat"})),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(turn["conversation"], json!(selected));
    let completed = wait_for_detail(&client, RESEARCH_CHAT, |row| {
        row["turns"][0]["state"] == "completed"
    })
    .await;
    assert_eq!(completed["id"], json!(selected));
    assert_eq!(completed["turns"][0]["text"], "Continue the direct chat");
    service.stop().await;
}

#[test]
fn workspace_manifest_validates_before_binding_or_creating_state() {
    let f = Fixture::new();
    let output = f.check();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_dir(&f.dir).unwrap().count(), 0);
    for (field, invalid) in [
        ("owner", json!(" ")),
        ("origin", json!("http://workspace.example.org")),
        ("agents", json!(["missing"])),
    ] {
        let mut candidate = f.manifest.clone();
        candidate["privateWorkspace"][field] = invalid;
        fs::write(&f.config, candidate.to_string()).unwrap();
        assert!(!f.check().status.success(), "accepted invalid {field}");
        assert_eq!(fs::read_dir(&f.dir).unwrap().count(), 0);
    }
}

fn issue_fixture_key(f: &Fixture, directory: &Path) {
    let status = Command::new(BINARY)
        .current_dir(f.root.path())
        .env_clear()
        .args(["workspace", "issue-key", "--directory"])
        .arg(directory)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "test key issuance failed: {status}");
}

#[tokio::test]
async fn workspace_preflight_matches_loopback_startup_readiness() {
    let f = Fixture::new();
    let mut manifest = f.manifest.clone();
    let lease = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = lease.local_addr().unwrap().port();
    let workspace_origin = format!("http://127.0.0.1:{port}");
    manifest["privateWorkspace"]["origin"] = json!(workspace_origin);
    manifest["privateWorkspace"]["browserLogin"] = json!(true);
    fs::write(&f.config, manifest.to_string()).unwrap();

    let check = f.check();
    let diagnostic = String::from_utf8(check.stderr).unwrap();
    assert_eq!(check.status.code(), Some(1), "{diagnostic}");
    assert!(
        diagnostic.contains("Missing workspace access key"),
        "{diagnostic}"
    );
    assert!(diagnostic.contains("workspace issue-key"), "{diagnostic}");
    assert!(check.stdout.is_empty());
    assert_eq!(fs::read_dir(&f.dir).unwrap().count(), 0);
    issue_fixture_key(&f, &f.dir);

    drop(lease);
    let check = f.check();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    assert_eq!(fs::read_dir(&f.dir).unwrap().count(), 1);
    let service = Service(f.command("--serve").stdout(Stdio::null()).spawn().unwrap());
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(1))
        .build()
        .unwrap();
    for url in [format!("{workspace_origin}/login")] {
        let mut ready = false;
        for _ in 0..100 {
            if client
                .get(&url)
                .send()
                .await
                .is_ok_and(|res| res.status() == StatusCode::OK)
            {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(ready, "{url} did not return HTTP 200");
    }
    service.stop().await;
}

#[test]
fn workspace_http_requires_an_exact_numeric_loopback_origin_and_native_login() {
    let f = Fixture::new();
    let mut manifest = f.manifest.clone();
    let long_directory = f.dir.join("a".repeat(128));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&long_directory)
        .unwrap();
    manifest["privateWorkspace"]["directory"] = json!(long_directory);
    issue_fixture_key(&f, &long_directory);
    for (origin, login, valid) in [
        ("http://127.0.0.1:8787", true, true),
        ("http://127.0.0.1:8787", false, false),
        ("http://127.0.0.1:8787/", true, false),
        ("http://127.0.0.1:0", true, false),
        ("http://localhost:8787", true, false),
        ("http://0.0.0.0:8787", true, false),
        ("http://192.0.2.1:8787", true, false),
        ("http://example.org:8787", true, false),
    ] {
        manifest["privateWorkspace"]["origin"] = json!(origin);
        manifest["privateWorkspace"]["browserLogin"] = json!(login);
        fs::write(&f.config, manifest.to_string()).unwrap();
        let output = f.check();
        assert_eq!(
            output.status.success(),
            valid,
            "{origin} (login={login}): {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read_dir(&long_directory).unwrap().count(), 1);
    }
}

#[test]
fn workspace_cli_issues_and_rotates_only_an_owner_private_key_verifier() {
    let f = Fixture::new();
    let issue = |rotate| {
        let mut command = Command::new(BINARY);
        command.env_clear().current_dir(f.root.path());
        command
            .args(["workspace", "issue-key", "--directory"])
            .arg(&f.dir);
        if rotate {
            command.arg("--rotate");
        }
        command.stdin(Stdio::null()).output().unwrap()
    };
    let path = f.dir.join("workspace-access-key.sha256");
    let absent = issue(true);
    assert!(!absent.status.success() && absent.stdout.is_empty());
    assert!(!path.exists());
    let first = issue(false);
    assert!(
        first.status.success(),
        "access key issuance failed: {}",
        String::from_utf8_lossy(&first.stderr)
    );
    let key = String::from_utf8(first.stdout).unwrap();
    assert!(key.starts_with("swk_") && key.trim_end().len() == 47);
    let before = fs::read(&path).unwrap();
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        !before
            .windows(key.trim_end().len())
            .any(|w| w == key.trim_end().as_bytes())
    );
    let duplicate = issue(false);
    assert!(!duplicate.status.success() && duplicate.stdout.is_empty());
    assert_eq!(fs::read(&path).unwrap(), before);
    let lock = fs::File::open(&f.dir).unwrap();
    lock.try_lock().unwrap();
    let blocked = issue(true);
    assert!(!blocked.status.success() && blocked.stdout.is_empty());
    assert_eq!(fs::read(&path).unwrap(), before);
    drop(lock);
    let next = issue(true);
    assert!(next.status.success());
    assert!(String::from_utf8_lossy(&next.stdout).starts_with("swk_"));
    assert!(next.stdout != key.as_bytes());
    assert_ne!(fs::read(&path).unwrap(), before);
    assert_eq!(fs::read_dir(&f.dir).unwrap().count(), 1);
}

#[test]
fn workspace_browser_login_refuses_missing_or_unsafe_verifiers_before_startup() {
    let f = Fixture::new();
    let mut manifest = f.manifest.clone();
    manifest["privateWorkspace"]["browserLogin"] = json!(true);
    manifest["agents"].as_array_mut().unwrap().truncate(1);
    fs::write(&f.config, manifest.to_string()).unwrap();
    let path = f.dir.join("workspace-access-key.sha256");
    let refused = || {
        let output = f.command("--serve").output().unwrap();
        assert!(!output.status.success());
        assert!(!f.dir.join("workspace.json").exists());
        assert!(!f.dir.join("workspace.sock").exists());
        String::from_utf8(output.stderr).unwrap()
    };
    let offline_refused = || {
        let output = f.command("--check-startup").output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(!f.dir.join("workspace.json").exists());
        assert!(!f.dir.join("workspace.sock").exists());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains("platform=workspace category=login-verifier"),
            "{stderr}"
        );
        assert!(!stderr.contains("not a verifier"), "{stderr}");
    };
    assert!(refused().contains("Missing workspace access key"));
    offline_refused();
    fs::write(&path, b"not a verifier").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(refused().contains("Invalid workspace access-key verifier"));
    offline_refused();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(refused().contains("Unsafe or oversized journal"));
    offline_refused();
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&f.config, &path).unwrap();
    assert!(refused().contains("Private workspace:"));
    offline_refused();
    fs::remove_file(&path).unwrap();
    let issued = Command::new(BINARY)
        .env_clear()
        .args(["workspace", "issue-key", "--directory"])
        .arg(&f.dir)
        .output()
        .unwrap();
    assert!(issued.status.success());
    let prior = fs::read(&path).unwrap();
    let offline = f.command("--check-startup").output().unwrap();
    assert!(
        offline.status.success(),
        "{}",
        String::from_utf8_lossy(&offline.stderr)
    );
    assert!(!f.dir.join("workspace.json").exists());
    assert!(!f.dir.join("workspace.sock").exists());
    assert_eq!(fs::read(&path).unwrap(), prior);
    assert_eq!(fs::read_dir(&f.dir).unwrap().count(), 1);
    assert_eq!(fs::read_to_string(&f.config).unwrap(), manifest.to_string());
}

#[test]
fn workspace_rejects_a_socket_path_that_cannot_be_bound() {
    let f = Fixture::new();
    assert!(f.check().status.success());
    let too_long = f.dir.join("a".repeat(128));
    fs::DirBuilder::new().mode(0o700).create(&too_long).unwrap();
    let socket = too_long.join("workspace.sock");
    assert!(std::os::unix::net::SocketAddr::from_pathname(&socket).is_err());
    let mut manifest = f.manifest.clone();
    manifest["privateWorkspace"]["directory"] = json!(too_long);
    fs::write(&f.config, manifest.to_string()).unwrap();
    for mode in ["--check-config", "--serve"] {
        let output = f.command(mode).output().unwrap();
        assert!(
            !output.status.success(),
            "{mode} accepted an unbindable socket"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("use a shorter privateWorkspace.directory"),
            "{stderr}"
        );
        assert!(!stderr.contains(too_long.to_str().unwrap()));
        assert_eq!(fs::read_dir(&too_long).unwrap().count(), 0);
    }
}

#[test]
fn workspace_rejects_an_unsafe_parent_before_binding() {
    let f = Fixture::new();
    let parent = f.root.path().join("shared");
    let workspace = parent.join("work");
    fs::DirBuilder::new().mode(0o700).create(&parent).unwrap();
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&workspace)
        .unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o777)).unwrap();
    let mut manifest = f.manifest.clone();
    manifest["privateWorkspace"]["directory"] = json!(workspace.canonicalize().unwrap());
    fs::write(&f.config, manifest.to_string()).unwrap();
    let check = f.check();
    assert!(
        !check.status.success(),
        "admitted a workspace below a shared writable directory"
    );
    assert_eq!(fs::read_dir(workspace).unwrap().count(), 0);
}

#[test]
fn workspace_rejects_an_unsafe_ancestor_of_agent_state() {
    let f = Fixture::new();
    let parent = f.root.path().join("shared-state");
    fs::DirBuilder::new().mode(0o700).create(&parent).unwrap();
    let state = parent.join("agents");
    fs::rename(f.manifest["stateDir"].as_str().unwrap(), &state).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o777)).unwrap();
    let mut manifest = f.manifest.clone();
    manifest["stateDir"] = json!(state);
    fs::write(&f.config, manifest.to_string()).unwrap();
    assert!(
        !f.check().status.success(),
        "admitted agent state below a shared writable directory"
    );
    assert!(!state.join("research/sessions.json").exists());
    assert_eq!(fs::read_dir(&f.dir).unwrap().count(), 0);
}

#[test]
fn workspace_rejects_non_private_session_bindings_before_serve() {
    let f = Fixture::new();
    let bindings = f.root.path().join("agents/research/sessions.json");
    fs::write(
        &bindings,
        r#"{"version":2,"sessions":[],"selectedBackends":[]}"#,
    )
    .unwrap();
    fs::set_permissions(&bindings, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(
        !f.check().status.success(),
        "admitted a non-private agent session binding file"
    );
    assert_eq!(fs::read_dir(&f.dir).unwrap().count(), 0);
}

#[tokio::test]
async fn private_workspace_guards_its_pages_and_chat_routes() {
    let f = Fixture::new();
    let (service, client) = f.start().await;
    for (who, status) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some("another-owner"), StatusCode::FORBIDDEN),
    ] {
        for path in ["/", "/workspace.js", "/favicon.svg", "/api/workspace"] {
            assert_eq!(
                call(&client, Method::GET, path, who, None, None)
                    .await
                    .unwrap()
                    .status(),
                status
            );
        }
    }
    let page = call(&client, Method::GET, "/", Some(OWNER), None, None)
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains(r#"rel="icon" type="image/svg+xml" href="/favicon.svg""#));
    assert!(page.contains(r#"class="brand-mark" src="/favicon.svg""#));
    let icon = call(
        &client,
        Method::GET,
        "/favicon.svg",
        Some(OWNER),
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(icon.status(), StatusCode::OK);
    assert_eq!(
        icon.headers()["content-type"],
        "image/svg+xml; charset=utf-8"
    );
    assert_eq!(
        icon.text().await.unwrap(),
        include_str!("../assets/favicon.svg")
    );
    assert_eq!(
        call(
            &client,
            Method::GET,
            RESEARCH_CHAT,
            Some("another-owner"),
            None,
            None
        )
        .await
        .unwrap()
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &client,
            Method::POST,
            RESEARCH_TURNS,
            Some(OWNER),
            None,
            Some(json!({"revision":0,"text":"not admitted"}))
        )
        .await
        .unwrap()
        .status(),
        StatusCode::FORBIDDEN
    );
    service.stop().await;
    assert!(!f.dir.join("workspace.sock").exists());
}

#[tokio::test]
async fn prompts_are_durable_and_routed_to_separate_agent_sessions() {
    let mut f = Fixture::new();
    let build = json!({"id":"build","config":f.manifest["agents"][0]["config"]});
    f.manifest["agents"].as_array_mut().unwrap().push(build);
    f.manifest["privateWorkspace"]["agents"] = json!(["research", "build"]);
    fs::write(&f.config, f.manifest.to_string()).unwrap();
    let (service, client) = f.start().await;
    let mut paths = Vec::new();
    let mut sessions = Vec::new();
    let first_text = "First fixture message with /sample/reports/report.txt";
    for (agent, text) in [
        ("research", first_text),
        ("build", "Second fixture message"),
    ] {
        let path = format!("/api/agents/{agent}/chat");
        let turn = format!("{path}/turns");
        let response = call(
            &client,
            Method::POST,
            &turn,
            Some(OWNER),
            Some(ORIGIN),
            Some(json!({"text":text, "revision":0})),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        for _ in 0..200 {
            let current: Value = call(&client, Method::GET, &path, Some(OWNER), None, None)
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if current["turns"][0]["state"] == "completed" {
                assert_eq!(current["turns"][0]["text"], text);
                let reply = current["turns"][0]["reply"].as_str().unwrap();
                sessions.push(
                    uuid::Uuid::parse_str(reply.strip_prefix(&format!("{text} via ")).unwrap())
                        .unwrap(),
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        paths.push(path);
        assert_eq!(paths.len(), sessions.len(), "turn did not durably complete");
    }
    assert_ne!(sessions[0], sessions[1]);
    service.stop().await;
    let (restarted, client) = f.start().await;
    let current: Value = call(&client, Method::GET, &paths[0], Some(OWNER), None, None)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(current["turns"].as_array().unwrap().len(), 1);
    assert_eq!(
        current["turns"][0]["reply"],
        format!("{first_text} via {}", sessions[0])
    );
    let response = call(
        &client,
        Method::POST,
        &format!("{}/turns", paths[0]),
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"text":"Resumed fixture message", "revision":current["revision"]})),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let settled = wait_for_detail(&client, &paths[0], |doc| {
        doc["turns"][1]["state"] == "completed"
    })
    .await;
    assert_eq!(
        settled["turns"][1]["reply"],
        format!("Resumed fixture message via {}", sessions[0])
    );
    restarted.stop().await;
}

async fn wait_for_detail(client: &Client, path: &str, check: impl Fn(&Value) -> bool) -> Value {
    let mut last = Value::Null;
    for _ in 0..200 {
        let detail = call(client, Method::GET, path, Some(OWNER), None, None)
            .await
            .unwrap();
        assert_eq!(detail.status(), StatusCode::OK);
        let detail: Value = detail.json().await.unwrap();
        if check(&detail) {
            return detail;
        }
        last = detail;
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("workspace condition did not settle: {last}");
}

#[tokio::test]
async fn workspace_does_not_complete_or_retry_a_turn_without_a_reply() {
    let mut f = Fixture::new();
    let script = f.root.path().join("script.json");
    let counter = f.root.path().join("prompt-count");
    let blank_prefix = " \t".repeat(32 * 1024);
    let visible = "Verified response";
    let visible_prefix = format!(
        "{visible}{}",
        " ".repeat(blank_prefix.len() - visible.len())
    );
    let actions = json!([
        {"stopReason":"end_turn"},
        {"stopReason":"end_turn", "text":" \t\n "},
        {"stopReason":"end_turn", "text":"\u{feff}"},
        {"stopReason":"end_turn", "text":"\u{feff}\u{2003}\u{a0}"},
        {"stopReason":"end_turn", "text":"\u{feff}Verified response\u{feff}"},
        {"error":true},
        {"stopReason":"end_turn", "text":"Verified response"},
        {"stopReason":"end_turn", "text":format!("{blank_prefix}Text after the saved limit")},
        {"stopReason":"end_turn", "text":format!("{blank_prefix}\u{2003}\u{feff}")},
        {"stopReason":"end_turn", "text":format!("{blank_prefix}\u{7} ")},
        {"stopReason":"end_turn", "text":format!("{visible_prefix}More text")},
    ]);
    fs::write(&script, actions.to_string()).unwrap();
    f.manifest["agents"][0]["config"]["acp"]["args"] = json!([]);
    f.manifest["agents"][0]["config"]["acp"]["env"] = json!({
        "ACP_FIXTURE_MATRIX_SCRIPT": script,
        "ACP_FIXTURE_MATRIX_COUNTER": counter,
    });
    fs::write(&f.config, f.manifest.to_string()).unwrap();

    let (service, client) = f.start().await;
    let mut latest = Value::Null;
    let expected = [
        ("stopped", "", false),
        ("stopped", " \t\n ", false),
        ("stopped", "\u{feff}", false),
        ("stopped", "\u{feff}\u{2003}\u{a0}", false),
        ("completed", "\u{feff}Verified response\u{feff}", false),
        ("interrupted", "", false),
        ("completed", "Verified response", false),
        ("completed", blank_prefix.as_str(), true),
        ("stopped", blank_prefix.as_str(), true),
        ("stopped", blank_prefix.as_str(), true),
        ("completed", visible_prefix.as_str(), true),
    ];
    for (index, (state, reply, truncated)) in expected.into_iter().enumerate() {
        let sent = call(
            &client,
            Method::POST,
            RESEARCH_TURNS,
            Some(OWNER),
            Some(ORIGIN),
            Some(json!({"revision":index, "text":format!("Fixture message {}", index + 1)})),
        )
        .await
        .unwrap();
        assert_eq!(sent.status(), StatusCode::ACCEPTED);
        let sent: Value = sent.json().await.unwrap();
        let detail = wait_for_detail(&client, RESEARCH_CHAT, |row| {
            row["turns"][index]["state"].is_string() && row["turns"][index]["state"] != "running"
        })
        .await;
        let settled = &detail["turns"][index];
        assert_eq!(settled["id"], sent["id"]);
        assert_eq!(settled["state"], state);
        assert_eq!(settled["reply"].as_str().unwrap_or_default(), reply);
        assert_eq!(settled["reply_truncated"], truncated);
        assert_eq!(detail["turns"].as_array().unwrap().len(), index + 1);
        assert_eq!(
            fs::read_to_string(&counter).unwrap(),
            (index + 1).to_string()
        );
        if index > 0 {
            assert_eq!(detail["id"], latest["id"]);
        }
        latest = detail;
    }
    service.stop().await;

    let (restarted, client) = f.start().await;
    let readback = call(&client, Method::GET, RESEARCH_CHAT, Some(OWNER), None, None)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(readback["id"], latest["id"]);
    assert_eq!(readback["turns"], latest["turns"]);
    assert_eq!(
        fs::read_to_string(counter).unwrap(),
        expected.len().to_string()
    );
    restarted.stop().await;
}

#[tokio::test]
async fn only_the_owner_can_cancel_the_exact_running_turn() {
    let f = Fixture::new();
    let (service, client) = f.start().await;
    let sent: Value = call(
        &client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"text":"Hold for cancellation", "revision":0})),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let path = format!(
        "/api/conversations/{}",
        sent["conversation"].as_str().unwrap()
    );
    let cancel = format!("{path}/turns/{}/cancel", sent["id"].as_str().unwrap());
    wait_for_detail(&client, &path, |doc| {
        doc["progress"]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("Hold for cancellation"))
    })
    .await;
    for (who, origin) in [("another-owner", Some(ORIGIN)), (OWNER, None)] {
        assert_eq!(
            call(&client, Method::POST, &cancel, Some(who), origin, None)
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        call(
            &client,
            Method::POST,
            &format!("{path}/turns/{}/cancel", uuid::Uuid::new_v4()),
            Some(OWNER),
            Some(ORIGIN),
            None
        )
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call(
            &client,
            Method::POST,
            &cancel,
            Some(OWNER),
            Some(ORIGIN),
            None
        )
        .await
        .unwrap()
        .status(),
        StatusCode::ACCEPTED
    );
    wait_for_detail(&client, &path, |doc| {
        doc["turns"][0]["state"] == "cancelled"
    })
    .await;
    assert_eq!(
        call(
            &client,
            Method::POST,
            &cancel,
            Some(OWNER),
            Some(ORIGIN),
            None
        )
        .await
        .unwrap()
        .status(),
        StatusCode::CONFLICT
    );
    service.stop().await;
}

#[tokio::test]
async fn workspace_settings_are_revisioned_and_cannot_change_host_authority() {
    let f = Fixture::new();
    let (service, client) = f.start().await;
    let path = "/api/settings";
    let settings = call(&client, Method::GET, path, Some(OWNER), None, None)
        .await
        .unwrap();
    assert_eq!(settings.status(), StatusCode::OK);
    let settings: Value = settings.json().await.unwrap();
    assert_eq!(
        settings,
        json!({"revision":1,"defaultAgent":null,"showLiveProgress":true})
    );
    let save = json!({"revision":1,"defaultAgent":"research","showLiveProgress":false});
    for (who, origin) in [("another-owner", Some(ORIGIN)), (OWNER, None)] {
        assert_eq!(
            call(
                &client,
                Method::PATCH,
                path,
                Some(who),
                origin,
                Some(save.clone())
            )
            .await
            .unwrap()
            .status(),
            StatusCode::FORBIDDEN
        );
    }
    let mut invalid = save.clone();
    invalid["defaultAgent"] = json!("build");
    assert_eq!(
        call(
            &client,
            Method::PATCH,
            path,
            Some(OWNER),
            Some(ORIGIN),
            Some(invalid)
        )
        .await
        .unwrap()
        .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut invalid = save.clone();
    invalid["connector"] = json!({"enabled":true});
    assert_eq!(
        call(
            &client,
            Method::PATCH,
            path,
            Some(OWNER),
            Some(ORIGIN),
            Some(invalid)
        )
        .await
        .unwrap()
        .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let saved = call(
        &client,
        Method::PATCH,
        path,
        Some(OWNER),
        Some(ORIGIN),
        Some(save.clone()),
    )
    .await
    .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    let saved: Value = saved.json().await.unwrap();
    assert_eq!(
        saved,
        json!({"revision":2,"defaultAgent":"research","showLiveProgress":false})
    );
    assert_eq!(
        call(
            &client,
            Method::PATCH,
            path,
            Some(OWNER),
            Some(ORIGIN),
            Some(save)
        )
        .await
        .unwrap()
        .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        fs::read_to_string(&f.config).unwrap(),
        f.manifest.to_string()
    );
    service.stop().await;
    let (restarted, client) = f.start().await;
    let settings: Value = call(&client, Method::GET, path, Some(OWNER), None, None)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(settings, saved);
    restarted.stop().await;
}

#[tokio::test]
async fn restart_after_interruption_keeps_history_without_replaying() {
    let f = Fixture::new();
    let (mut service, client) = f.start().await;
    call(
        &client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"text":"Hold for cancellation", "revision":0})),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    wait_for_detail(&client, RESEARCH_CHAT, |doc| {
        doc["progress"]["text"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    })
    .await;
    service.0.kill().unwrap();
    assert!(!service.0.wait().unwrap().success());
    // A trusted host operator can remove a stale socket only after proving the
    // old server is gone. Startup must not unlink an unknown listener itself.
    let socket = f.dir.join("workspace.sock");
    assert!(socket.exists());
    let journal = f.dir.join("workspace.json");
    let before = fs::read(&journal).unwrap();
    let blocked = f.command("--serve").output().unwrap();
    assert!(!blocked.status.success());
    let stderr = String::from_utf8_lossy(&blocked.stderr);
    assert!(stderr.contains("Workspace socket address is already in use"));
    assert!(stderr.contains("owned stale socket with no listener"));
    assert!(!stderr.contains(socket.to_str().unwrap()));
    assert!(socket.exists());
    assert_eq!(
        fs::read(journal).unwrap(),
        before,
        "failed bind changed the journal"
    );
    fs::remove_file(socket).unwrap();
    let (restarted, client) = f.start().await;
    let row = wait_for_detail(&client, RESEARCH_CHAT, |doc| {
        doc["turns"][0]["state"] == "interrupted"
    })
    .await;
    assert_eq!(row["turns"].as_array().unwrap().len(), 1);
    assert!(row["progress"].is_null());
    restarted.stop().await;
}

#[test]
fn existing_socket_entries_are_reported_without_replacing_them() {
    use std::os::unix::{fs::MetadataExt, net::UnixListener};

    for entry in ["active", "regular", "symlink"] {
        let f = Fixture::new();
        let socket = f.dir.join("workspace.sock");
        let listener = match entry {
            "active" => Some(UnixListener::bind(&socket).unwrap()),
            "regular" => {
                fs::write(&socket, b"preserve this file").unwrap();
                None
            }
            _ => {
                std::os::unix::fs::symlink(&f.config, &socket).unwrap();
                None
            }
        };
        let before = fs::symlink_metadata(&socket).unwrap();
        let blocked = f.command("--serve").output().unwrap();
        assert!(!blocked.status.success(), "{entry} entry was accepted");
        let stderr = String::from_utf8_lossy(&blocked.stderr);
        assert!(
            stderr.contains("Workspace socket address is already in use"),
            "{stderr}"
        );
        assert!(!stderr.contains(socket.to_str().unwrap()));
        let after = fs::symlink_metadata(&socket).unwrap();
        assert_eq!(
            (before.dev(), before.ino(), before.mode()),
            (after.dev(), after.ino(), after.mode())
        );
        assert!(!f.dir.join("workspace.json").exists());
        if entry == "regular" {
            assert_eq!(fs::read(&socket).unwrap(), b"preserve this file");
        } else if entry == "symlink" {
            assert_eq!(fs::read_link(&socket).unwrap(), f.config);
        }
        drop(listener);
    }
}

async fn start_fixture_turn(client: &Client, text: &str) -> (String, String) {
    let turn: Value = call(
        client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"revision":0, "text":text})),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let path = format!(
        "/api/conversations/{}",
        turn["conversation"].as_str().unwrap()
    );
    let cancel = format!("{path}/turns/{}/cancel", turn["id"].as_str().unwrap());
    (path, cancel)
}

async fn request_cancel(client: &Client, path: &str) {
    let response = call(client, Method::POST, path, Some(OWNER), Some(ORIGIN), None)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

async fn wait_for_file(path: &Path) {
    for _ in 0..200 {
        if path.is_file() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!(
        "Native fixture did not reach {}",
        path.file_name().unwrap().to_string_lossy()
    );
}

fn native_fixture(flag: Option<&str>) -> Fixture {
    let mut f = Fixture::new();
    let mut agent = json!({
        "transport":"native", "command":"/usr/bin/python3",
        "args":[concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/native_api.py")],
        "env":{"NATIVE_FIXTURE_ROOT": f.root.path()}
    });
    if let Some(flag) = flag {
        agent["env"][flag] = json!("1");
    }
    f.manifest["agents"][0]["config"]["acp"] = agent;
    fs::write(&f.config, f.manifest.to_string()).unwrap();
    f
}

#[tokio::test]
async fn workspace_hides_cached_native_commands_after_owned_server_exits() {
    let mut f = native_fixture(Some("NATIVE_FIXTURE_MODEL_LIFETIME"));
    let root = f.root.path();
    // Reuse the real native HTTP/SSE fixture, adding a read-only request audit
    // and a switchable mismatched session receipt for this test alone.
    let audit = r#"
import http.server, os, pathlib, runpy, sys
root = pathlib.Path(os.environ['NATIVE_FIXTURE_ROOT'])

class AuditedServer(http.server.ThreadingHTTPServer):
    def __init__(self, address, handler):
        class AuditedHandler(handler):
            def handle_api(self):
                if self.path != '/api/event':
                    with (root / 'catalog-requests').open('a') as requests:
                        requests.write(f'{self.command} {self.path}\n')
                super().handle_api()

            def reply(self, body=None, status=200):
                if (root / 'catalog-foreign').exists() and self.command == 'GET' and self.path.startswith('/api/session/ses_') and self.path.count('/') == 3 and status == 200:
                    body = {'data': dict(body['data'], id='ses_foreign')}
                super().reply(body, status)

        super().__init__(address, AuditedHandler)

http.server.ThreadingHTTPServer = AuditedServer
runpy.run_path(sys.argv.pop(1), run_name='__main__')
"#;
    let args = f.manifest["agents"][0]["config"]["acp"]["args"]
        .as_array_mut()
        .unwrap();
    args.splice(..0, [json!("-B"), json!("-c"), json!(audit)]);
    fs::write(&f.config, f.manifest.to_string()).unwrap();

    let (service, client) = f.start().await;
    let starts_path = root.join("native-model-starts");
    let requests_path = root.join("catalog-requests");
    let initial = wait_for_detail(&client, RESEARCH_CHAT, |_| true).await;
    assert!(initial.get("nativeCommands").is_none());
    assert!(!starts_path.exists(), "opening chat launched a backend");

    fs::write(root.join("release"), "").unwrap();
    let (path, _) = start_fixture_turn(&client, "Establish native commands").await;
    let settled =
        wait_for_detail(&client, &path, |doc| doc["turns"][0]["state"] != "running").await;
    assert_eq!(settled["turns"][0]["state"], "completed");
    let healthy = wait_for_detail(&client, RESEARCH_CHAT, |doc| {
        doc["nativeCommands"]
            .as_array()
            .is_some_and(|commands| commands.iter().any(|row| row["name"] == "/fixture"))
    })
    .await;
    assert_eq!(healthy["id"], settled["id"]);
    let before = fs::read_to_string(&requests_path).unwrap();
    let starts = fs::read_to_string(&starts_path).unwrap();
    assert_eq!(starts.lines().count(), 1);
    let state_path = root.join("native-state.json");
    let state_before = fs::read(&state_path).unwrap();
    let state: Value = serde_json::from_slice(&state_before).unwrap();
    let sessions = state["sessions"].as_object().unwrap();
    assert_eq!(sessions.len(), 1);
    let session = sessions.keys().next().unwrap();
    let checked_healthy = wait_for_detail(&client, RESEARCH_CHAT, |_| true).await;
    assert_eq!(checked_healthy["nativeCommands"], healthy["nativeCommands"]);

    fs::write(root.join("catalog-foreign"), "").unwrap();
    let foreign = wait_for_detail(&client, RESEARCH_CHAT, |_| true).await;
    fs::remove_file(root.join("catalog-foreign")).unwrap();
    fs::write(root.join("native-model-stop"), "").unwrap();
    wait_for_file(&root.join("native-model-exited")).await;

    let disconnected = wait_for_detail(&client, RESEARCH_CHAT, |_| true).await;
    assert_eq!(disconnected["id"], healthy["id"]);
    assert_eq!(disconnected["executionContext"]["binding"], "saved");
    let after = fs::read_to_string(&requests_path).unwrap();
    assert_eq!(fs::read(&state_path).unwrap(), state_before);
    assert_eq!(fs::read_to_string(&starts_path).unwrap(), starts);
    // The already-disconnected transport can report interrupt failure during
    // shutdown, independently of listener cleanup and child reap.
    let _ = service.stop_status().await;
    assert!(!f.dir.join("workspace.sock").exists());
    assert!(
        disconnected.get("nativeCommands").is_none(),
        "exited native backend still advertises cached commands: {}",
        disconnected["nativeCommands"]
    );
    assert!(foreign.get("nativeCommands").is_none(), "foreign receipt");
    let expected = format!("GET /api/session/{session}\n");
    assert_eq!(after.strip_prefix(&before).unwrap(), expected.repeat(2));
}

#[tokio::test]
async fn workspace_cancellation_during_native_preparation_prevents_dispatch() {
    let f = native_fixture(Some("NATIVE_FIXTURE_HOLD_PROMPT_PREPARATION"));
    let (service, client) = f.start().await;
    let (path, cancel) = start_fixture_turn(&client, "Do not dispatch").await;
    wait_for_file(&f.root.path().join("preparing-prompt")).await;
    request_cancel(&client, &cancel).await;
    fs::write(f.root.path().join("release-preparation"), "").unwrap();
    let detail = wait_for_detail(&client, &path, |doc| doc["turns"][0]["state"] != "running").await;
    let state: Value =
        serde_json::from_slice(&fs::read(f.root.path().join("native-state.json")).unwrap())
            .unwrap();
    assert!(
        state["sessions"]
            .as_object()
            .unwrap()
            .values()
            .all(|row| row["submissions"] == 0),
        "post-cancel native dispatch occurred"
    );
    assert_eq!(detail["turns"][0]["state"], "cancelled");
    service.stop().await;
}

#[tokio::test]
async fn workspace_reports_native_completion_when_interrupt_is_not_confirmed() {
    let f = native_fixture(Some("NATIVE_FIXTURE_FINISH_DESPITE_INTERRUPT"));
    let (service, client) = f.start().await;
    let (path, cancel) = start_fixture_turn(&client, "Finish normally").await;
    wait_for_file(&f.root.path().join("started")).await;
    request_cancel(&client, &cancel).await;
    let detail = wait_for_detail(&client, &path, |doc| doc["turns"][0]["state"] != "running").await;
    assert_eq!(
        detail["turns"][0]["state"], "completed",
        "native interrupt request is not a terminal result"
    );
    assert_eq!(detail["turns"][0]["reply"], "reply:Finish normally");
    service.stop().await;
}

#[tokio::test]
async fn workspace_reports_acp_completion_when_backend_did_not_cancel() {
    let f = Fixture::new();
    let (service, client) = f.start().await;
    let (path, cancel) = start_fixture_turn(&client, "Finish despite cancellation").await;
    wait_for_detail(&client, &path, |doc| {
        doc["progress"]["text"]
            .as_str()
            .is_some_and(|s| s.starts_with("Finish despite cancellation"))
    })
    .await;
    request_cancel(&client, &cancel).await;
    let settled =
        wait_for_detail(&client, &path, |doc| doc["turns"][0]["state"] != "running").await;
    assert_eq!(settled["turns"][0]["state"], "completed");
    service.stop().await;
}

#[tokio::test]
async fn workspace_retires_transport_after_uncertain_interrupt_before_reusing_session() {
    let f = native_fixture(Some("NATIVE_FIXTURE_UNCERTAIN_INTERRUPT"));
    let (service, client) = f.start().await;
    let (path, cancel) = start_fixture_turn(&client, "Finish while interruption is pending").await;
    let root = f.root.path();
    wait_for_file(&root.join("started")).await;
    request_cancel(&client, &cancel).await;
    wait_for_file(&root.join("interrupt-pending")).await;
    let first = wait_for_detail(&client, &path, |doc| doc["turns"][0]["state"] != "running").await;
    assert_eq!(first["turns"][0]["state"], "completed");
    fs::remove_file(root.join("started")).unwrap();
    fs::remove_file(root.join("release")).unwrap();
    let response = call(
        &client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"revision": first["revision"], "text": "Follow-up"})),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    wait_for_file(&root.join("started")).await;
    assert_eq!(
        fs::read_to_string(root.join("backend-starts"))
            .unwrap()
            .lines()
            .count(),
        2,
        "new turn reused transport with unresolved cancellation"
    );
    fs::write(root.join("apply-interrupt"), "").unwrap();
    fs::write(root.join("release"), "").unwrap();
    let detail = wait_for_detail(&client, &path, |doc| doc["turns"][1]["state"] != "running").await;
    assert_eq!(detail["turns"][1]["state"], "completed");
    let state: Value =
        serde_json::from_slice(&fs::read(root.join("native-state.json")).unwrap()).unwrap();
    assert_eq!(state["sessions"].as_object().unwrap().len(), 1);
    service.stop().await;
}

#[tokio::test]
async fn orderly_stop_retains_a_reply_during_transport_retirement() {
    let mut f = Fixture::new();
    let closing = f.root.path().join("fixture-closing");
    let release = f.root.path().join("release-close");
    f.manifest["agents"][0]["config"]["acp"]["env"] = json!({
        "ACP_ECHO_FIXTURE_CLOSING": closing,
        "ACP_ECHO_FIXTURE_RELEASE_CLOSE": release,
    });
    fs::write(&f.config, f.manifest.to_string()).unwrap();
    let (service, client) = f.start().await;
    let (path, cancel) = start_fixture_turn(&client, "Finish despite cancellation").await;
    let held = wait_for_detail(&client, &path, |doc| {
        doc["progress"]["text"]
            .as_str()
            .is_some_and(|text| text.starts_with("Finish despite cancellation via "))
    })
    .await;
    request_cancel(&client, &cancel).await;
    // EOF here means the gateway collected the successful response and is
    // reaping the old transport. A second turn still cannot enter this session.
    wait_for_file(&closing).await;
    let early = call(
        &client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"revision": held["revision"], "text": "Too early"})),
    )
    .await
    .unwrap();
    assert_eq!(early.status(), StatusCode::CONFLICT);
    let stop = service.stop();
    let settle = async {
        // Check the durable terminal result before allowing the old peer to exit.
        for _ in 0..200 {
            let result = (|| -> rusqlite::Result<Vec<u8>> {
                let db = rusqlite::Connection::open_with_flags(
                    f.dir.join("workspace.json"),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                db.query_row("SELECT body FROM turns ORDER BY seq LIMIT 1", [], |r| {
                    r.get(0)
                })
            })();
            if let Ok(bytes) = result {
                let turn: Value = serde_json::from_slice(&bytes).unwrap();
                if turn["state"] != "running" {
                    fs::write(&release, "").unwrap();
                    return turn["state"].clone();
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("shutdown did not settle the journal before backend exit");
    };
    let (_, state) = tokio::join!(stop, settle);
    assert_eq!(state, "completed", "shutdown lost a collected result");
    let (service, client) = f.start().await;
    let detail = wait_for_detail(&client, &path, |doc| doc["turns"][0]["state"] != "running").await;
    assert_eq!(
        detail["turns"][0]["state"], "completed",
        "shutdown lost a collected result"
    );
    assert!(
        detail["turns"][0]["reply"]
            .as_str()
            .unwrap()
            .starts_with("Finish despite cancellation via ")
    );
    assert_eq!(detail["turns"].as_array().unwrap().len(), 1);
    service.stop().await;
}

#[tokio::test]
async fn orderly_stop_reports_failed_workspace_settlement() {
    let f = Fixture::new();
    let (service, client) = f.start().await;
    let (path, _) = start_fixture_turn(&client, "Hold for cancellation").await;
    wait_for_detail(&client, &path, |doc| doc["progress"]["text"].is_string()).await;
    fs::set_permissions(
        f.dir.join("workspace.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert!(
        !service.stop_status().await.success(),
        "reported clean shutdown despite failed settlement"
    );
}

#[tokio::test]
async fn uncertain_native_admission_retires_transport_without_replaying() {
    let f = native_fixture(Some("NATIVE_FIXTURE_FAIL_FIRST_PROMPT_ACK"));
    let (service, client) = f.start().await;
    let (path, _) = start_fixture_turn(&client, "Unconfirmed fixture prompt").await;
    let first = wait_for_detail(&client, &path, |doc| doc["turns"][0]["state"] != "running").await;
    assert_eq!(first["turns"][0]["state"], "interrupted");
    let root = f.root.path();
    fs::write(root.join("release"), "").unwrap();
    let response = call(
        &client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"revision": first["revision"], "text": "Follow-up"})),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let detail = wait_for_detail(&client, &path, |doc| doc["turns"][1]["state"] != "running").await;
    assert_eq!(detail["turns"][1]["reply"], "reply:Follow-up");
    assert_eq!(
        fs::read_to_string(root.join("backend-starts"))
            .unwrap()
            .lines()
            .count(),
        2,
        "follow-up reused a transport with unconfirmed admission"
    );
    let state: Value =
        serde_json::from_slice(&fs::read(root.join("native-state.json")).unwrap()).unwrap();
    let sessions = state["sessions"].as_object().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions.values().next().unwrap()["submissions"], 2);
    service.stop().await;
}

#[tokio::test]
async fn workspace_rejects_native_interactions_and_keeps_one_binding() {
    let f = native_fixture(None);
    fs::write(f.root.path().join("release"), "").unwrap();
    let (service, client) = f.start().await;
    let (path, _) = start_fixture_turn(&client, "permission").await;
    let first = wait_for_detail(&client, &path, |doc| doc["turns"][0]["state"] != "running").await;
    assert_eq!(first["turns"][0]["state"], "completed");
    let response = call(
        &client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"revision": first["revision"], "text": "form"})),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let second = wait_for_detail(&client, &path, |doc| doc["turns"][1]["state"] != "running").await;
    assert_eq!(second["turns"][1]["state"], "completed");
    let state: Value =
        serde_json::from_slice(&fs::read(f.root.path().join("native-state.json")).unwrap())
            .unwrap();
    let bindings: Value = serde_json::from_slice(
        &fs::read(f.root.path().join("agents/research/sessions.json")).unwrap(),
    )
    .unwrap();
    let bindings = bindings["sessions"].as_array().unwrap();
    assert_eq!(bindings.len(), 1);
    let binding = |connector| {
        bindings
            .iter()
            .find(|row| row["connector"] == connector)
            .unwrap()
    };
    let workspace = binding("workspace");
    let session = &state["sessions"][workspace["sessionId"].as_str().unwrap()];
    assert_eq!(session["decisions"], json!(["reject"]));
    assert_eq!(session["formCancelled"], true);
    assert!(session["formAnswers"].is_null());
    assert_eq!(session["submissions"], 2);
    for route in ["/chat", "/widget.js", "/test", "/test-embedded", "/ws"] {
        let response = call(&client, Method::GET, route, Some(OWNER), Some(ORIGIN), None)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{route}");
    }
    service.stop().await;
}

#[tokio::test]
async fn workspace_command_preview_explains_host_visibility_without_exposing_arguments() {
    const COMMAND: &str = r#"/usr/bin/bash -lc "printf workspace-preview-fixture""#;
    const DISPLAY: &str = "printf workspace-preview-fixture";
    for show_arguments in [None, Some(false), Some(true)] {
        let mut f = Fixture::new();
        let script = f.root.path().join("preview-script.json");
        let count = f.root.path().join("preview-counter");
        let updates = [
            json!({"sessionUpdate":"tool_call","toolCallId":"reported","title":COMMAND,
                "kind":"execute","status":"in_progress",
                "rawInput":{"type":"commandExecution","command":COMMAND}}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"reported","status":"completed",
                "rawOutput":{"output":"fixture-unselected-output"}}),
            json!({"sessionUpdate":"tool_call","toolCallId":"unreported","title":"terminal",
                "kind":"execute","status":"in_progress"}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"unreported","status":"completed"}),
        ];
        let updates: Vec<_> = updates
            .into_iter()
            .map(|update| json!({"update":update}))
            .collect();
        fs::write(
            &script,
            json!([{"updates":updates,"text":"Fixture done.","stopReason":"end_turn"}]).to_string(),
        )
        .unwrap();
        f.manifest["agents"][0]["config"]["acp"] = json!({
            "command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],
            "env":{"ACP_FIXTURE_MATRIX_SCRIPT":script,"ACP_FIXTURE_MATRIX_COUNTER":count}
        });
        let mut options = json!({"mode":"events","showOutputFor":[]});
        if let Some(show) = show_arguments {
            options["showArguments"] = json!(show);
        }
        f.manifest["agents"][0]["config"]["toolMessages"] = options;
        fs::write(&f.config, f.manifest.to_string()).unwrap();
        let (service, client) = f.start().await;
        let turn: Value = call(
            &client,
            Method::POST,
            RESEARCH_TURNS,
            Some(OWNER),
            Some(ORIGIN),
            Some(json!({"revision":0,"text":"Review harmless command activity"})),
        )
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
        let detail = wait_for_detail(&client, RESEARCH_CHAT, |doc| {
            doc["turns"][0]["state"] == "completed" && doc["turns"][0]["activityAvailable"] == true
        })
        .await;
        assert_eq!(detail["turns"][0]["reply"], "Fixture done.");
        let path = format!(
            "/api/conversations/{}/turns/{}/activity",
            turn["conversation"].as_str().unwrap(),
            turn["id"].as_str().unwrap()
        );
        assert_eq!(
            call(&client, Method::GET, &path, None, None, None)
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let view: Value = call(&client, Method::GET, &path, Some(OWNER), None, None)
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let rows = view["activity"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row["status"], "completed");
            assert_eq!(row["kind"], "execute");
        }
        assert!(view["toolOutput"].as_array().unwrap().is_empty());
        assert!(!view.to_string().contains("fixture-unselected-output"));
        let reported = rows.iter().find(|row| row["id"] == "reported").unwrap();
        let unreported = rows.iter().find(|row| row["id"] == "unreported").unwrap();
        if show_arguments == Some(true) {
            assert_eq!(reported["commandPreview"], "available");
            assert_eq!(reported["command"], COMMAND);
            assert_eq!(reported["commandDisplay"], DISPLAY);
            assert_eq!(unreported["commandPreview"], "unreported");
            assert!(unreported["commandDisplay"].is_null());
            assert!(unreported["command"].is_null());
        } else {
            assert_eq!(reported["commandPreview"], "hidden");
            assert_eq!(unreported["commandPreview"], "hidden");
            assert!(!view.to_string().contains(COMMAND));
            assert!(!view.to_string().contains(DISPLAY));
            assert!(!detail.to_string().contains(COMMAND));
            assert!(!detail.to_string().contains(DISPLAY));
            assert!(rows.iter().all(|row| row["command"].is_null()
                && row["commandDisplay"].is_null()
                && row["arguments"].is_null()));
        }
        service.stop().await;
    }
}

#[tokio::test]
async fn workspace_keeps_codex_native_tool_names_with_arguments_hidden() {
    let mut f = Fixture::new();
    f.manifest["agents"][0]["config"]["acp"] = json!({
        "defaultBackend": "codex",
        "backends": {"codex": {"command":"builtin:codex","args":[],
            "env":{"CODEX_PATH":env!("CARGO_BIN_EXE_acp-fixture"),"ACP_CODEX_FIXTURE":"1"}}}
    });
    f.manifest["agents"][0]["config"]["toolMessages"] =
        json!({"showArguments":false,"showOutputFor":[]});
    fs::write(&f.config, f.manifest.to_string()).unwrap();
    let (service, client) = f.start().await;
    let turn: Value = call(
        &client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"revision":0,"text":"workspace-native-tools"})),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let chat = format!(
        "/api/conversations/{}",
        turn["conversation"].as_str().unwrap()
    );
    let activity = format!("{chat}/turns/{}/activity", turn["id"].as_str().unwrap());
    wait_for_detail(&client, &chat, |doc| {
        doc["turns"][0]["state"] == "completed"
    })
    .await;
    let recorded: Value = call(&client, Method::GET, &activity, Some(OWNER), None, None)
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let rows = recorded["activity"].as_array().unwrap();
    assert_eq!(rows.len(), 5, "{recorded}");
    let row = |id: &str| rows.iter().find(|row| row["id"] == id).unwrap();
    assert_eq!(row("native-shell")["title"], "Command");
    assert_eq!(row("native-shell")["kind"], "execute");
    assert_eq!(row("native-shell")["commandPreview"], "hidden");
    // Explicit native MCP identity must not acquire shell preview metadata,
    // even when its name resembles the built-in command tool.
    assert!(
        rows.iter()
            .filter(|row| row["id"] != "native-shell")
            .all(|row| row["commandPreview"].is_null())
    );
    assert_eq!(row("native-read")["label"], "Reading");
    assert_eq!(row("native-edit")["label"], "Editing");
    assert_eq!(row("native-mcp")["title"], "exec_command");
    assert_eq!(row("native-mcp")["kind"], "tool");
    assert_eq!(row("native-mcp-read")["title"], "read");
    assert_eq!(row("native-mcp-read")["kind"], "tool");
    assert!(row("native-mcp-read")["label"].is_null());
    assert!(rows.iter().all(|row| row["status"] == "completed"
        && row["arguments"].is_null()
        && row["command"].is_null()));
    let wire = recorded.to_string();
    assert!(!wire.contains("fixture-private") && !wire.contains("/fixture/private"));
    service.stop().await;
}

#[tokio::test]
async fn workspace_live_activity_and_opt_in_approval_are_scoped_and_once_only() {
    let mut f = Fixture::new();
    let approval_receipt = f.root.path().join("approval-response.json");
    f.manifest["agents"][0]["config"]["acp"] = json!({
        "command":env!("CARGO_BIN_EXE_acp-fixture"),
        "args":[],
        "env":{"ACP_FIXTURE_PERMISSION_RESPONSE":approval_receipt},
    });
    f.manifest["privateWorkspace"]["toolApprovals"] = json!(true);
    f.manifest["agents"][0]["config"]["toolMessages"]["showArguments"] = json!(false);
    fs::write(&f.config, f.manifest.to_string()).unwrap();

    let (service, client) = f.start().await;
    let attention = |owner: Option<&'static str>| {
        call(&client, Method::GET, "/api/attention", owner, None, None)
    };
    assert_eq!(
        attention(None).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        attention(Some("another-owner")).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        attention(Some(OWNER))
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        json!([])
    );
    let turn: Value = call(
        &client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"revision":0, "text":"workspace-approval"})),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let path = format!(
        "/api/conversations/{}",
        turn["conversation"].as_str().unwrap()
    );
    let turn_id = turn["id"].as_str().unwrap();
    let pending = wait_for_detail(&client, &path, |doc| {
        doc["progress"]["activity"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["id"] == "workspace-tool"
                    && row["status"] == "running"
                    && row["kind"] == "execute"
            })
        }) && doc["progress"]["approvals"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1)
    })
    .await;
    assert_eq!(pending["progress"]["status"], "working");
    let activity = pending["progress"]["activity"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "workspace-tool")
        .unwrap();
    assert_eq!(activity["title"], "Command");
    assert!(activity["command"].is_null());
    assert!(activity["arguments"].is_null());
    let approval = pending["progress"]["approvals"][0].clone();
    assert_eq!(approval["title"], "Run fixture command");
    assert_eq!(approval["canApprove"], true);
    assert!(
        approval["preview"]
            .as_str()
            .is_some_and(|preview| preview.contains("printf workspace-approval")),
        "command preview was not derived from the native operation"
    );
    let approval_id = approval["id"].as_str().unwrap();
    let approval_path = format!("{path}/turns/{turn_id}/approvals/{approval_id}");
    let overview = attention(Some(OWNER)).await.unwrap();
    assert_eq!(overview.headers()["cache-control"], "no-store");
    assert_eq!(
        overview.json::<Value>().await.unwrap(),
        json!([{"agent":"research", "conversation":turn["conversation"], "count":1}])
    );

    let foreign = format!(
        "/api/conversations/{}/turns/{turn_id}/approvals/{approval_id}",
        uuid::Uuid::new_v4()
    );
    assert_eq!(
        call(
            &client,
            Method::POST,
            &foreign,
            Some(OWNER),
            Some(ORIGIN),
            Some(json!({"decision":"approve"})),
        )
        .await
        .unwrap()
        .status(),
        StatusCode::NOT_FOUND
    );
    for (owner, origin) in [("another-owner", Some(ORIGIN)), (OWNER, None)] {
        assert_eq!(
            call(
                &client,
                Method::POST,
                &approval_path,
                Some(owner),
                origin,
                Some(json!({"decision":"approve"})),
            )
            .await
            .unwrap()
            .status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        call(
            &client,
            Method::POST,
            &approval_path,
            Some(OWNER),
            Some(ORIGIN),
            Some(json!({"decision":"approve"})),
        )
        .await
        .unwrap()
        .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        call(
            &client,
            Method::POST,
            &approval_path,
            Some(OWNER),
            Some(ORIGIN),
            Some(json!({"decision":"approve"})),
        )
        .await
        .unwrap()
        .status(),
        StatusCode::CONFLICT,
        "an exact native approval must be single-use"
    );
    let settled = wait_for_detail(&client, &path, |doc| {
        doc["turns"][0]["state"] == "completed"
    })
    .await;
    assert_eq!(settled["turns"][0]["reply"], "approved once");
    assert!(settled["progress"].is_null());
    let response: Value = serde_json::from_slice(&fs::read(&approval_receipt).unwrap()).unwrap();
    assert_eq!(
        response["result"]["outcome"],
        json!({"outcome":"selected", "optionId":"allow-once"}),
        "approval selected anything other than the offered one-time native option"
    );
    let denial_turn: Value = call(
        &client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"revision":settled["revision"], "text":"workspace-denial"})),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let denial_turn_id = denial_turn["id"].as_str().unwrap();
    let pending_denial = wait_for_detail(&client, &path, |doc| {
        doc["progress"]["approvals"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1)
    })
    .await;
    let denial_id = pending_denial["progress"]["approvals"][0]["id"]
        .as_str()
        .unwrap();
    assert_eq!(
        call(
            &client,
            Method::POST,
            &format!("{path}/turns/{denial_turn_id}/approvals/{denial_id}"),
            Some(OWNER),
            Some(ORIGIN),
            Some(json!({"decision":"deny"})),
        )
        .await
        .unwrap()
        .status(),
        StatusCode::ACCEPTED
    );
    let denied = wait_for_detail(&client, &path, |doc| {
        doc["turns"][1]["state"] == "completed"
    })
    .await;
    assert_eq!(denied["turns"][1]["reply"], "denied safely");
    assert_eq!(
        attention(Some(OWNER))
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        json!([])
    );
    let response: Value = serde_json::from_slice(&fs::read(&approval_receipt).unwrap()).unwrap();
    assert_eq!(
        response["result"]["outcome"],
        json!({"outcome":"selected", "optionId":"deny-once"}),
        "denial selected anything other than the offered one-time native option"
    );
    service.stop().await;
}

#[tokio::test]
async fn workspace_script_loads_the_shared_message_renderer_first() {
    let f = Fixture::new();
    let (service, client) = f.start().await;
    let script = call(
        &client,
        Method::GET,
        "/workspace.js",
        Some(OWNER),
        None,
        None,
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .text()
    .await
    .unwrap();
    assert_eq!(
        script,
        format!(
            "{}\n{}\n{}",
            include_str!("../assets/web-message-renderer.js"),
            include_str!("../assets/workspace.js"),
            include_str!("../assets/workspace-configuration.js"),
        )
    );
    service.stop().await;
}

#[tokio::test]
async fn owner_backend_choice_creates_distinct_chat_and_never_falls_back() {
    let f = Fixture::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let old_audit = f.root.path().join("old-fixture-audit");
    let old_pid_audit = f.root.path().join("old-fixture-pid");
    let new_audit = f.root.path().join("new-fixture-audit");
    let mut manifest = f.manifest.clone();
    manifest["privateWorkspace"]["origin"] = json!(origin);
    manifest["privateWorkspace"]["browserLogin"] = json!(true);
    manifest["privateWorkspace"]["backendChoices"] = json!({"research":["opencode","codex","pi"]});
    manifest["agents"][0]["config"]["acp"] = json!({
        "defaultBackend":"opencode", "command":env!("CARGO_BIN_EXE_acp-fixture"), "args":["--echo-prompt"],
        "backends":{
            "opencode":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":["--echo-prompt"],"env":{"ACP_FIXTURE_PROVIDER_AUDIT":old_audit,"ACP_FIXTURE_PID_AUDIT":old_pid_audit}},
            "codex":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":["--echo-prompt"],"env":{"ACP_FIXTURE_PROVIDER_AUDIT":new_audit}},
            "pi":{"command":f.root.path().join("missing-backend-fixture"),"args":[]}
        }
    });
    fs::write(&f.config, manifest.to_string()).unwrap();
    let key = Command::new(BINARY)
        .env_clear()
        .args(["workspace", "issue-key", "--directory"])
        .arg(&f.dir)
        .output()
        .unwrap();
    assert!(key.status.success());
    let key = std::str::from_utf8(&key.stdout).unwrap().trim();
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    drop(listener);
    async fn start(f: &Fixture, client: &Client, origin: &str, key: &str) -> (Service, String) {
        let mut service = Service(f.command("--serve").stdout(Stdio::null()).spawn().unwrap());
        for _ in 0..100 {
            assert!(service.0.try_wait().unwrap().is_none(), "gateway exited");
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
                return (
                    service,
                    login.headers()["set-cookie"]
                        .to_str()
                        .unwrap()
                        .split(';')
                        .next()
                        .unwrap()
                        .to_owned(),
                );
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("gateway did not start");
    }
    async fn get_chat(client: &Client, origin: &str, cookie: &str) -> Value {
        client
            .get(format!("{origin}{RESEARCH_CHAT}"))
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
    async fn wait_chat(client: &Client, origin: &str, cookie: &str, state: &str) -> Value {
        for _ in 0..200 {
            let chat = get_chat(client, origin, cookie).await;
            if chat["turns"]
                .as_array()
                .unwrap()
                .last()
                .is_some_and(|turn| turn["state"] == state)
            {
                return chat;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("chat did not reach {state}");
    }
    let (service, cookie) = start(&f, &client, &origin, key).await;
    let snapshot = get_chat(&client, &origin, &cookie).await;
    assert!(snapshot["id"].is_null());
    assert_eq!(snapshot["executionContext"]["backend"], "opencode");
    assert_eq!(
        snapshot["backendChoices"],
        json!([
            {"id":"opencode","available":true,"launcherStatus":"launcher configured"},
            {"id":"codex","available":true,"launcherStatus":"launcher configured"},
            {"id":"pi","available":false,"launcherStatus":"launcher unavailable"},
        ])
    );
    assert!(!snapshot.to_string().contains(old_audit.to_str().unwrap()));
    assert!(!old_audit.exists() && !new_audit.exists());
    let create = |cookie: &str, origin_header: &str, body: Value| {
        client
            .post(format!("{origin}{RESEARCH_CHAT}/new"))
            .header("Cookie", cookie)
            .header("Origin", origin_header)
            .json(&body)
    };
    let send = |cookie: &str, revision: Value, text: &str| {
        client
            .post(format!("{origin}{RESEARCH_TURNS}"))
            .header("Cookie", cookie)
            .header("Origin", &origin)
            .json(&json!({"revision":revision,"text":text}))
    };
    let first =
        json!({"conversation":null,"revision":0,"backend":"codex","archive_previous":false});
    assert_eq!(
        create("", &origin, first.clone())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        create(&cookie, "https://other.invalid", first.clone())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let mut unknown = first.clone();
    unknown["backend"] = json!("unknown");
    assert_eq!(
        create(&cookie, &origin, unknown)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut missing = first.clone();
    missing["backend"] = json!("pi");
    assert_eq!(
        create(&cookie, &origin, missing)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FAILED_DEPENDENCY
    );
    let mut forbidden_field = first.clone();
    forbidden_field["command"] = json!("unapproved");
    assert_eq!(
        create(&cookie, &origin, forbidden_field)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    for command in [
        "/",
        "/SEARCH",
        "/file",
        "/status",
        "/backend",
        "/backend list",
        "  /BACKEND\tcodex ",
        "/bridge-config soulsteads model",
        "/bridge_config pi auth fixture-private-value",
        "/help",
        "/commands all 2",
        "/h",
        "/stop",
        "/cancel",
        "/model x",
        "/models",
        "/effort list",
        "/mode",
        "/agent",
        "/config",
        "/compact",
        "/clear",
        "/reset",
        "/restart",
        "/p",
        "/projects",
        "/s",
        "/sessions",
        "/m",
        "/mirror",
        "/r",
        "/reload",
        "/d",
        "/detach",
        "/resume",
        "/recover",
        "/approve",
        "/deny",
    ] {
        let rejected = send(&cookie, json!(0), command).send().await.unwrap();
        assert_eq!(
            rejected.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "{command}"
        );
        assert_eq!(
            rejected.text().await.unwrap(),
            "Workspace control commands must be handled in the Workspace UI. Use its command menu."
        );
    }
    let still_empty = get_chat(&client, &origin, &cookie).await;
    assert!(still_empty["id"].is_null());
    assert!(
        !old_audit.exists() && !new_audit.exists(),
        "control admission launched a backend"
    );
    assert_eq!(get_chat(&client, &origin, &cookie).await["revision"], 0);
    // An actual native command not owned by the bridge remains a prompt.
    assert_eq!(
        send(&cookie, json!(0), "/fixture-native Original prompt")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    let first_chat = wait_chat(&client, &origin, &cookie, "completed").await;
    let old_id = first_chat["id"].clone();
    assert!(old_audit.exists() && !new_audit.exists());
    let old_reply = first_chat["turns"][0]["reply"].clone();
    let old_launch = fs::read(&old_audit).unwrap();
    assert_eq!(
        send(&cookie, first_chat["revision"].clone(), "/backend codex")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let unchanged = get_chat(&client, &origin, &cookie).await;
    assert_eq!(unchanged["revision"], first_chat["revision"]);
    assert_eq!(unchanged["turns"], first_chat["turns"]);
    assert_eq!(fs::read(&old_audit).unwrap(), old_launch);
    assert!(!new_audit.exists());
    assert_eq!(
        send(
            &cookie,
            first_chat["revision"].clone(),
            "Hold for cancellation"
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::ACCEPTED
    );
    let running = wait_chat(&client, &origin, &cookie, "running").await;
    let proposed = json!({"conversation":old_id,"revision":running["revision"],"backend":"codex","archive_previous":true});
    assert_eq!(
        create(&cookie, &origin, proposed.clone())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let cancel = format!(
        "{origin}/api/conversations/{}/turns/{}/cancel",
        old_id.as_str().unwrap(),
        running["turns"][1]["id"].as_str().unwrap()
    );
    client
        .post(cancel)
        .header("Origin", &origin)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let cancelled = wait_chat(&client, &origin, &cookie, "cancelled").await;
    assert_eq!(
        send(
            &cookie,
            cancelled["revision"].clone(),
            "Idle completed turn"
        )
        .send()
        .await
        .unwrap()
        .status(),
        StatusCode::ACCEPTED
    );
    let prior = wait_chat(&client, &origin, &cookie, "completed").await;
    let prior_pid: i32 = fs::read_to_string(&old_pid_audit).unwrap().parse().unwrap();
    assert_eq!(
        unsafe { libc::kill(prior_pid, 0) },
        0,
        "fixture transport is still owned before archive"
    );
    let selection = json!({"conversation":old_id,"revision":prior["revision"],"backend":"codex","archive_previous":true});
    let mut unconfirmed = selection.clone();
    unconfirmed["archive_previous"] = json!(false);
    assert_eq!(
        create(&cookie, &origin, unconfirmed)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let responses = tokio::join!(
        create(&cookie, &origin, selection.clone()).send(),
        create(&cookie, &origin, selection.clone()).send()
    );
    let mut statuses = vec![responses.0.unwrap().status(), responses.1.unwrap().status()];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    for _ in 0..100 {
        if unsafe { libc::kill(prior_pid, 0) } != 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_ne!(
        unsafe { libc::kill(prior_pid, 0) },
        0,
        "archived direct fixture child was not reaped"
    );
    let active = get_chat(&client, &origin, &cookie).await;
    assert_ne!(active["id"], old_id);
    assert_eq!(active["selectedBackend"], "codex");
    assert_eq!(active["executionContext"]["backend"], "codex");
    assert_eq!(active["revision"], prior["revision"].as_u64().unwrap() + 1);
    assert_eq!(active["turns"], json!([]));
    assert!(
        !new_audit.exists(),
        "selecting a backend started a provider process"
    );
    assert_eq!(
        send(&cookie, prior["revision"].clone(), "Stale tab")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        send(&cookie, active["revision"].clone(), "Selected prompt")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    let selected = wait_chat(&client, &origin, &cookie, "completed").await;
    assert!(new_audit.exists());
    let old_url = format!("{origin}/api/conversations/{}", old_id.as_str().unwrap());
    let old: Value = client
        .get(&old_url)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(old["archived"], true);
    assert_eq!(old["turns"][0]["reply"], old_reply);
    service.stop().await;
    let (service, cookie) = start(&f, &client, &origin, key).await;
    let retained = get_chat(&client, &origin, &cookie).await;
    assert_eq!(retained["id"], selected["id"]);
    assert_eq!(retained["selectedBackend"], "codex");
    assert_eq!(retained["turns"], selected["turns"]);
    service.stop().await;
    manifest["privateWorkspace"]["backendChoices"] = json!({"research":["opencode"]});
    fs::write(&f.config, manifest.to_string()).unwrap();
    let count_before = fs::read(&new_audit).unwrap();
    let old_count = fs::read(&old_audit).unwrap();
    let (service, cookie) = start(&f, &client, &origin, key).await;
    let revoked = get_chat(&client, &origin, &cookie).await;
    assert_eq!(
        revoked["executionContext"]["backendChoiceUnavailable"],
        true
    );
    assert_eq!(
        send(&cookie, revoked["revision"].clone(), "Must not send")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FAILED_DEPENDENCY
    );
    assert_eq!(
        get_chat(&client, &origin, &cookie).await["revision"],
        revoked["revision"]
    );
    assert_eq!(fs::read(&new_audit).unwrap(), count_before);
    assert_eq!(
        fs::read(&old_audit).unwrap(),
        old_count,
        "revoked choice fell back to default"
    );
    let old: Value = client
        .get(old_url)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(old["turns"][0]["reply"], old_reply);
    service.stop().await;
}

#[tokio::test]
async fn missing_absolute_backend_rejects_workspace_send_before_admission() {
    let f = Fixture::new();
    let missing = f.root.path().join("private-fixture-backend");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let mut manifest = f.manifest.clone();
    manifest["privateWorkspace"]["origin"] = json!(origin);
    manifest["privateWorkspace"]["browserLogin"] = json!(true);
    manifest["agents"][0]["config"]["acp"]["command"] = json!(missing);
    fs::write(&f.config, manifest.to_string()).unwrap();
    let issued = Command::new(BINARY)
        .current_dir(f.root.path())
        .env_clear()
        .args(["workspace", "issue-key", "--directory"])
        .arg(&f.dir)
        .output()
        .unwrap();
    assert!(issued.status.success());
    let key = std::str::from_utf8(&issued.stdout).unwrap().trim();
    let check = f.check();
    let stderr = String::from_utf8(check.stderr).unwrap();
    assert_eq!(check.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("backend executable for agent research"),
        "{stderr}"
    );
    assert!(!stderr.contains("private-fixture-backend"), "{stderr}");
    drop(listener);
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();

    async fn start_loopback(
        f: &Fixture,
        client: &Client,
        origin: &str,
        key: &str,
    ) -> (Service, String) {
        let mut service = Service(f.command("--serve").stdout(Stdio::null()).spawn().unwrap());
        for _ in 0..100 {
            assert!(service.0.try_wait().unwrap().is_none(), "gateway exited");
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
        panic!("gateway did not start");
    }

    let snapshot = |cookie: String| {
        client
            .get(format!("{origin}{RESEARCH_CHAT}"))
            .header("Cookie", cookie)
    };
    let post = |cookie: String, text| {
        client
            .post(format!("{origin}{RESEARCH_TURNS}"))
            .header("Origin", &origin)
            .header("Cookie", cookie)
            .json(&json!({"revision":0,"text":text}))
    };

    let (service, cookie) = start_loopback(&f, &client, &origin, key).await;
    let response = post(cookie.clone(), "unsent control").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::FAILED_DEPENDENCY);
    let body = response.text().await.unwrap();
    assert!(body.contains("Message not sent") && body.contains("agent configuration"));
    assert!(!body.contains("private-fixture-backend"));
    let row: Value = snapshot(cookie).send().await.unwrap().json().await.unwrap();
    assert_eq!(row["revision"], 0);
    assert_eq!(row["turns"], json!([]));
    service.stop().await;

    manifest["agents"][0]["config"]["acp"]["command"] = json!(env!("CARGO_BIN_EXE_acp-fixture"));
    fs::write(&f.config, manifest.to_string()).unwrap();
    assert!(f.check().status.success());
    let (service, cookie) = start_loopback(&f, &client, &origin, key).await;
    let row: Value = snapshot(cookie.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(row["revision"], 0);
    assert_eq!(row["turns"], json!([]));
    let response = post(cookie.clone(), "explicit retry control")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    for _ in 0..100 {
        let row: Value = snapshot(cookie.clone())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if row["turns"][0]["state"] == "completed" {
            assert_eq!(row["revision"], 1);
            assert_eq!(row["turns"].as_array().unwrap().len(), 1);
            assert!(
                row["turns"][0]["reply"]
                    .as_str()
                    .unwrap()
                    .contains("explicit retry control")
            );
            service.stop().await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("explicit retry did not complete");
}

#[tokio::test]
async fn workspace_native_team_activity_keeps_scoped_observations_only() {
    let mut fixture = Fixture::new();
    let script = fixture.root.path().join("team-script.json");
    let count = fixture.root.path().join("team-prompt-count");
    let started = fixture.root.path().join("team-started");
    let release = fixture.root.path().join("team-release");
    let start = |id| {
        json!({"update":{"sessionUpdate":"tool_call","toolCallId":id,
        "name":"delegate_group","status":"pending","rawInput":{"tasks":["private-task-content"]}}})
    };
    let progress = |id, mut raw: Value| {
        raw["joined_result_pending"] = true.into();
        json!({"update":{"sessionUpdate":"tool_call_update","toolCallId":id,"status":"in_progress","rawOutput":raw}})
    };
    let group = |id, group, status| progress(id, json!({"group_id":group,"group_status":status}));
    let role = |id, group, role, child, status| {
        progress(
            id,
            json!({
                "group_id":group,"role":role,"child_session":child,
                "task_id":format!("private-task-{child}"),"child_status":status
            }),
        )
    };
    let terminal = |id, truncated| {
        json!({"update":{"sessionUpdate":"tool_call_update","toolCallId":id,
        "status":"completed","_meta":{"soulsteads":{"attempt_id":id,"tool":"delegate_group","status":"ok","truncated":truncated}},
        "rawOutput":{"output":"private-artifact-content"}}})
    };
    let first = "private-attempt-one";
    let second = "private-attempt-two";
    let third = "private-attempt-three";
    let fourth = "private-attempt-four";
    let left = "private-group-one";
    let right = "private-group-two";
    let mut updates = vec![
        group("private-orphan", left, "reviewed"),
        start(first),
        group(first, left, "reserved"),
        role(first, left, "worker_1", "private-child-a", "reserved"),
        role(first, left, "worker_1", "private-child-a", "reserved"),
        start(second),
        group(second, right, "reserved"),
        role(second, right, "worker_1", "private-child-b", "reserved"),
        role(second, right, "worker_2", "private-child-c", "reserved"),
        role(second, right, "worker_2", "private-child-c", "completed"),
        role(
            first,
            left,
            "worker_1",
            "private-child-conflict",
            "completed",
        ),
        group(first, left, "partial"),
        terminal(first, true),
        role(first, left, "reviewer", "private-child-late", "completed"),
        role(second, right, "worker_1", "private-child-b", "completed"),
        role(second, right, "worker_1", "private-child-b", "reserved"),
        role(second, right, "reviewer", "private-child-d", "reserved"),
        role(second, right, "reviewer", "private-child-d", "completed"),
        group(second, right, "reviewed"),
        terminal(second, false),
        terminal(second, false),
        start(third),
        group(third, left, "reserved"),
        start(fourth),
        group(fourth, right, "reserved"),
        role(fourth, right, "worker_1", "private-child-b", "reserved"),
        role(fourth, right, "worker_1", "private-child-b", "completed"),
        role(fourth, right, "worker_2", "private-child-c", "reserved"),
        role(fourth, right, "worker_2", "private-child-c", "completed"),
        role(fourth, right, "reviewer", "private-child-d", "reserved"),
        role(fourth, right, "reviewer", "private-child-d", "completed"),
        group(fourth, right, "reviewed"),
        terminal(fourth, false),
    ];
    let mut wrong_session = role(third, left, "worker_1", "private-child-wrong", "reserved");
    wrong_session["sessionId"] = "another-session".into();
    updates.push(wrong_session);
    updates.push(
        json!({"update":{"sessionUpdate":"tool_call","toolCallId":"read-demo","name":"read_file",
        "title":"Read fixture","status":"pending","rawInput":{"path":"ordinary.txt"}}}),
    );
    updates.push(
        json!({"update":{"sessionUpdate":"tool_call_update","toolCallId":"read-demo",
        "status":"completed","rawOutput":{"output":"ordinary selected output"}}}),
    );
    let mut actions = vec![json!({"updates":updates,"text":"Lead report",
        "startedFile":started,"releaseFile":release,"stopReason":"end_turn"})];
    actions
        .extend((0..8).map(|_| json!({"tool":true,"text":"Later turn","stopReason":"end_turn"})));
    fs::write(&script, json!(actions).to_string()).unwrap();
    let config = &mut fixture.manifest["agents"][0]["config"];
    config["acp"] = json!({"defaultBackend":"soulsteads","backends":{"soulsteads":{
        "command":env!("CARGO_BIN_EXE_acp-fixture"),"env":{"ACP_FIXTURE_MATRIX_SCRIPT":script,"ACP_FIXTURE_MATRIX_COUNTER":count}
    }}});
    config["toolMessages"] = json!({"showArguments":true,"showOutputFor":["*"]});
    fs::write(&fixture.config, fixture.manifest.to_string()).unwrap();
    let (service, client) = fixture.start().await;
    let sent: Value = call(
        &client,
        Method::POST,
        RESEARCH_TURNS,
        Some(OWNER),
        Some(ORIGIN),
        Some(json!({"revision":0,"text":"Inspect the fixture team"})),
    )
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let detail = wait_for_detail(&client, RESEARCH_CHAT, |doc| {
        doc["progress"]["teams"][2]["toolStatus"] == "running"
    })
    .await;
    let live = &detail["progress"]["teams"];
    assert_eq!(
        live[0],
        json!({"status":"incomplete","roles":["reserved","unreported","unreported"]})
    );
    assert_eq!(
        live[1],
        json!({"status":"reviewed","roles":["completed","completed","completed"]})
    );
    assert_eq!(
        live[2],
        json!({"status":"unreported","roles":["unreported","unreported","unreported"],"toolStatus":"running"})
    );
    assert!(!detail.to_string().contains("private-"));
    let activity = format!(
        "/api/conversations/{}/turns/{}/activity",
        sent["conversation"].as_str().unwrap(),
        sent["id"].as_str().unwrap()
    );
    assert_eq!(
        call(&client, Method::GET, &activity, Some(OWNER), None, None)
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    fs::write(release, "").unwrap();
    let detail = wait_for_detail(&client, RESEARCH_CHAT, |doc| {
        doc["turns"][0]["state"] == "completed"
    })
    .await;
    let cached = &detail["recentActivity"];
    assert_eq!(cached["teams"][2]["status"], "unreported");
    assert_eq!(cached["teams"][2]["toolStatus"], "unfinished");
    assert_eq!(cached["teams"][3]["status"], "unreported");
    assert_eq!(cached["teams"][3]["toolStatus"], "completed");
    assert_eq!(
        cached["teams"][3]["roles"],
        json!(["unreported", "unreported", "unreported"])
    );
    assert!(!cached.to_string().contains("private-"));
    assert_eq!(cached["toolOutput"][0]["text"], "ordinary selected output");
    for (owner, result) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some("different-owner"), StatusCode::FORBIDDEN),
        (Some(OWNER), StatusCode::OK),
    ] {
        let response = call(&client, Method::GET, &activity, owner, None, None)
            .await
            .unwrap();
        assert_eq!(response.status(), result);
        if result == StatusCode::OK {
            assert_eq!(response.json::<Value>().await.unwrap(), *cached);
        }
    }

    for revision in 1..=8 {
        let response = call(
            &client,
            Method::POST,
            RESEARCH_TURNS,
            Some(OWNER),
            Some(ORIGIN),
            Some(json!({"revision":revision,"text":"Later fixture turn"})),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let detail = wait_for_detail(&client, RESEARCH_CHAT, |doc| {
            doc["turns"][revision]["state"] == "completed"
        })
        .await;
        assert!(detail["recentActivity"]["teams"].is_null());
    }
    assert_eq!(
        call(&client, Method::GET, &activity, Some(OWNER), None, None)
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(fs::read_to_string(&count).unwrap(), "9");
    service.stop().await;
}

#[tokio::test]
async fn manager_login_only_issues_on_private_socket_and_redeems_once() {
    const ISSUE: &str = "/workspace/login/manager/issue";
    const REDEEM: &str = "/workspace/login/manager/redeem";
    let f = Fixture::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let manager = format!("http://{}", other.local_addr().unwrap());
    let mut manifest = f.manifest.clone();
    manifest["privateWorkspace"]["origin"] = json!(origin);
    manifest["privateWorkspace"]["browserLogin"] = json!(true);
    manifest["privateWorkspace"]["managerLoginOrigin"] = json!(manager);
    fs::write(&f.config, manifest.to_string()).unwrap();
    let issued = Command::new(BINARY)
        .current_dir(f.root.path())
        .env_clear()
        .args(["workspace", "issue-key", "--directory"])
        .arg(&f.dir)
        .output()
        .unwrap();
    assert!(issued.status.success());
    let key = std::str::from_utf8(&issued.stdout).unwrap().trim();
    let socket = f.dir.join("manager-launch.sock");
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let issuer = Client::builder()
        .unix_socket(socket.clone())
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    drop(listener);
    let mut service = Service(f.command("--serve").stdout(Stdio::null()).spawn().unwrap());
    for _ in 0..200 {
        assert!(service.0.try_wait().unwrap().is_none(), "gateway exited");
        if socket.exists()
            && client
                .get(format!("{origin}/login"))
                .send()
                .await
                .is_ok_and(|response| response.status() == StatusCode::OK)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let public = client
        .post(format!("{origin}{ISSUE}"))
        .header("Origin", &origin)
        .bearer_auth(key)
        .send()
        .await
        .unwrap();
    assert!(!public.status().is_success());
    let private = |secret| issuer.post(format!("{origin}{ISSUE}")).bearer_auth(secret);
    assert_eq!(
        private("invalid").send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        private(key)
            .header("Host", "127.0.0.1:1")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let nonce: Value = private(key)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let ticket = nonce["ticket"].as_str().unwrap();
    assert_eq!(ticket.len(), 43);
    let redeem = |source: &str| {
        client
            .post(format!("{origin}{REDEEM}"))
            .header("Origin", source)
            .form(&[("ticket", ticket)])
    };
    let denied = redeem("http://127.0.0.1:1").send().await.unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert!(!denied.headers().contains_key("access-control-allow-origin"));
    assert!(!denied.headers().contains_key("set-cookie"));
    let accepted = redeem(&manager).send().await.unwrap();
    assert_eq!(accepted.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        accepted.headers()["access-control-allow-origin"]
            .to_str()
            .unwrap(),
        manager
    );
    assert_eq!(
        accepted.headers()["access-control-allow-credentials"],
        "true"
    );
    let cookie = accepted.headers()["set-cookie"].to_str().unwrap();
    assert!(cookie.contains("Secure; HttpOnly; SameSite=Strict"));
    let replay = redeem(&manager).send().await.unwrap();
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
    assert!(!replay.headers().contains_key("set-cookie"));
    let current = client
        .get(format!("{origin}/api/workspace"))
        .header("Cookie", cookie.split(';').next().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(current.status(), StatusCode::OK);
    service.stop().await;
    assert!(!socket.exists());
}
