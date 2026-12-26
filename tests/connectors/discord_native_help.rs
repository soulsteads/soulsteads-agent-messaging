use super::*;

const DISCORD_EPOCH: u64 = 1_420_070_400_000;
const CHANNEL: &str = "71001";
const GUILD: &str = "72001";
const COMMAND: &str = "73001";
const ACTOR: &str = "74001";

fn event(serial: u64, age_ms: u64) -> Value {
    let published = chrono::Utc::now().timestamp_millis() as u64 - DISCORD_EPOCH - age_ms;
    let id = ((published << 22) | serial).to_string();
    json!({"op":0,"t":"INTERACTION_CREATE","s":serial+10,"d":{
        "id":id,"type":2,"application_id":"70001","guild_id":GUILD,
        "channel":{"id":CHANNEL},"channel_id":CHANNEL,
        "token":format!("callback-fixture-{serial}"),
        "member":{"user":{"id":ACTOR,"bot":false}},
        "data":{"type":1,"id":COMMAND,"guild_id":GUILD,"name":"messaging_help","options":[]}
    }})
}

fn config(binding: bool) -> Value {
    let mut cfg = json!({"enabled":true,"allowedChannels":[CHANNEL],"allowedUsers":[ACTOR,"74002"],"ignoreUsers":["74002"]});
    if binding {
        cfg["nativeHelp"] = json!({"applicationId":"70001","guildId":GUILD,"commandId":COMMAND});
    }
    cfg
}

fn callbacks(requests: &[RecordedRequest]) -> Vec<&RecordedRequest> {
    requests
        .iter()
        .filter(|r| r.path.starts_with("/api/v10/interactions/"))
        .collect()
}

#[tokio::test]
async fn provisioned_discord_help_stays_private_and_scoped_on_the_real_gateway() -> Result<()> {
    assert_scoped_help_through_resume(json!({"op":7})).await
}

#[tokio::test]
async fn discord_resumable_invalid_session_replays_native_help() -> Result<()> {
    assert_scoped_help_through_resume(json!({"op":9,"d":true})).await
}

async fn assert_scoped_help_through_resume(reconnect: Value) -> Result<()> {
    let case = PROTOCOLS
        .iter()
        .find(|case| case.kind == "discord")
        .unwrap();
    let (mut run, root) =
        RunningReplay::start_with_fixture(case, false, false, None, Some((config(true), 0)), false)
            .await?;
    let valid = event(20, 0);
    let expected = format!(
        "/api/v10/interactions/{}/callback-fixture-20/callback",
        valid["d"]["id"].as_str().unwrap()
    );
    let result: Result<()> = async {
        for (serial, path, value) in [
            (1, "/d/application_id", json!("70002")),
            (2, "/d/guild_id", json!("72002")),
            (3, "/d/data/id", json!("73002")),
            (4, "/d/member/user/id", json!("74003")),
            (5, "/d/member/user/id", json!("74002")),
            (6, "/d/member/user/bot", json!(true)),
            (7, "/d/channel/id", json!("71002")),
            (8, "/d/guild_id", Value::Null),
            (9, "/d/data/name", json!("help")),
            (
                10,
                "/d/data/options",
                json!([{"name":"args","type":3,"value":"unexpected"}]),
            ),
            (11, "/d/token", json!("invalid/token")),
        ] {
            let mut rejected = event(serial, 0);
            *rejected
                .pointer_mut(path)
                .unwrap_or_else(|| panic!("fixture lacks {path}")) = value;
            run.fixture.enqueue_socket(rejected).await;
        }
        let mut disallowed_thread = event(12, 0);
        disallowed_thread["d"]["channel"] = json!({"id":"71002","parent_id":CHANNEL});
        disallowed_thread["d"]["channel_id"] = json!("71002");
        run.fixture.enqueue_socket(disallowed_thread).await;
        run.fixture.enqueue_socket(event(13, 10_000)).await;
        let mut global = event(14, 0);
        global["d"]["data"]
            .as_object_mut()
            .unwrap()
            .remove("guild_id");
        run.fixture.enqueue_socket(global).await;
        let mut foreign_registration = event(15, 0);
        foreign_registration["d"]["data"]["guild_id"] = json!("72002");
        run.fixture.enqueue_socket(foreign_registration).await;
        run.fixture.enqueue_socket(valid.clone()).await;
        let callback = run
            .fixture
            .wait_for_request("private Discord help callback", |r| r.path == expected)
            .await?;
        assert_eq!(callback.method, "POST");
        assert_eq!(callback.body["type"], 4);
        assert_eq!(callback.body["data"]["flags"], 64);
        assert_eq!(
            callback.body["data"]["allowed_mentions"]["parse"],
            json!([])
        );
        let text = callback.body["data"]["content"]
            .as_str()
            .context("missing Discord help")?;
        for name in ["!help", "!status", "!backend", "!bridge-config", "!model"] {
            assert!(text.contains(name), "{text}");
        }
        run.fixture.enqueue_socket(valid.clone()).await;
        let prior_inputs = run.fixture.socket_inputs.lock().await.len();
        let (replay_tx, replay_rx) = tokio::sync::oneshot::channel();
        *run.fixture.discord_handshake_dispatches.lock().await = Some(replay_rx);
        run.fixture.enqueue_socket(reconnect).await;
        let handshake = run
            .fixture
            .wait_for_socket_input_after("Discord resume", prior_inputs, |r| {
                r["op"] == 2 || r["op"] == 6
            })
            .await?;
        ensure!(
            handshake["op"] == 6,
            "resumable Discord session must send RESUME, got opcode {}",
            handshake["op"]
        );
        assert_eq!(handshake["d"]["seq"], 30);
        let missed = event(22, 0);
        let missed_path = format!(
            "/api/v10/interactions/{}/callback-fixture-22/callback",
            missed["d"]["id"].as_str().unwrap()
        );
        let mut wrong_guild = event(23, 0);
        wrong_guild["d"]["data"]["guild_id"] = json!("72002");
        replay_tx
            .send(vec![valid.clone(), event(24, 10_000), wrong_guild, missed])
            .expect("fixture receives missed dispatches before RESUMED");
        let second = event(21, 0);
        let second_path = format!(
            "/api/v10/interactions/{}/callback-fixture-21/callback",
            second["d"]["id"].as_str().unwrap()
        );
        run.fixture.enqueue_socket(second).await;
        run.fixture
            .wait_for_request("fresh native help after resume", |r| r.path == second_path)
            .await?;
        let replay = run
            .fixture
            .wait_for_request("fresh native help replayed before RESUMED", |r| {
                r.path == missed_path
            })
            .await?;
        assert_eq!(replay.body["data"]["flags"], 64);
        Ok(())
    }
    .await;
    let requests = run.cleanup().await;
    result?;
    let requests = requests?;
    let received = callbacks(&requests);
    assert_eq!(
        received.len(),
        3,
        "unexpected callback or replay: {received:?}"
    );
    assert_eq!(received.iter().filter(|r| r.path == expected).count(), 1);
    assert!(
        !requests
            .iter()
            .any(|r| is_output(case, r) || r.path.contains("/applications/")),
        "application writes or public replies were attempted"
    );
    assert!(rpc_audit(&root.path().join("rpc-audit.jsonl"), true)?.is_empty());
    Ok(())
}

async fn assert_help_inactive(discord: Value, app: &str) -> Result<()> {
    let case = PROTOCOLS
        .iter()
        .find(|case| case.kind == "discord")
        .unwrap();
    let (mut run, root) =
        RunningReplay::start_with_fixture(case, false, false, None, Some((discord, 0)), false)
            .await?;
    let mut slash = event(30, 0);
    slash["d"]["application_id"] = json!(app);
    run.fixture.enqueue_socket(slash).await;
    let (replay_tx, replay_rx) = tokio::sync::oneshot::channel();
    *run.fixture.discord_handshake_dispatches.lock().await = Some(replay_rx);
    run.fixture.enqueue_socket(json!({"op":7})).await;
    let mut fallback = discord_wire("!help", 41);
    fallback["d"]["channel_id"] = json!(CHANNEL);
    fallback["d"]["guild_id"] = json!(GUILD);
    fallback["d"]["author"]["id"] = json!(ACTOR);
    let reply: Result<RecordedRequest> = async {
        run.fixture
            .wait_for_socket_input(
                "Discord resume without a verified native command session",
                |r| r["op"] == 6,
            )
            .await?;
        let mut replay = event(32, 0);
        replay["d"]["application_id"] = json!(app);
        replay_tx.send(vec![replay]).expect("fixture awaits replay");
        run.fixture.enqueue_socket(fallback).await;
        run.fixture
            .wait_for_request("plain-text help remains available", |r| is_output(case, r))
            .await
    }
    .await;
    let requests = run.cleanup().await;
    assert!(
        output_text(case, &reply?)
            .unwrap_or_default()
            .contains("!model")
    );
    assert!(rpc_audit(&root.path().join("rpc-audit.jsonl"), true)?.is_empty());
    let requests = requests?;
    assert!(callbacks(&requests).is_empty());
    assert!(!requests.iter().any(|r| r.path.contains("/applications/")));
    Ok(())
}

#[tokio::test]
async fn unprovisioned_discord_help_neither_replies_nor_registers() -> Result<()> {
    assert_help_inactive(config(false), "70001").await
}

#[tokio::test]
async fn discord_help_refuses_binding_for_a_different_gateway_application() -> Result<()> {
    let mut discord = config(true);
    discord["nativeHelp"]["applicationId"] = json!("70002");
    assert_help_inactive(discord, "70002").await
}

#[tokio::test]
async fn discord_invalid_sequence_close_requires_new_ready() -> Result<()> {
    assert_fresh_session_after_invalidation(nonresumable_close(4007), "close 4007").await
}

#[tokio::test]
async fn discord_timed_out_session_close_requires_new_ready() -> Result<()> {
    assert_fresh_session_after_invalidation(nonresumable_close(4009), "close 4009").await
}

#[tokio::test]
async fn discord_unresumable_invalid_session_requires_new_ready() -> Result<()> {
    let frame = Message::Text(json!({"op":9,"d":false}).to_string().into());
    assert_fresh_session_after_invalidation(frame, "Invalid Session(false)").await
}

fn nonresumable_close(code: u16) -> Message {
    Message::Close(Some(axum::extract::ws::CloseFrame {
        code,
        reason: "fixture requires new session".into(),
    }))
}

async fn assert_fresh_session_after_invalidation(frame: Message, cause: &str) -> Result<()> {
    let case = PROTOCOLS
        .iter()
        .find(|case| case.kind == "discord")
        .unwrap();
    let (mut run, root) =
        RunningReplay::start_with_fixture(case, false, false, None, Some((config(true), 0)), false)
            .await?;
    let has_callback = |request: &RecordedRequest, serial| {
        request
            .path
            .ends_with(&format!("/callback-fixture-{serial}/callback"))
    };
    let result: Result<()> = async {
        let first = event(40, 0);
        run.fixture.enqueue_socket(first.clone()).await;
        run.fixture
            .wait_for_request("native help on the first READY", |r| has_callback(r, 40))
            .await?;
        let prior_inputs = run.fixture.socket_inputs.lock().await.len();
        let (before_ready_tx, before_ready_rx) = tokio::sync::oneshot::channel();
        *run.fixture.discord_handshake_dispatches.lock().await = Some(before_ready_rx);
        run.fixture.enqueue_frame(frame).await;
        let handshake = run
            .fixture
            .wait_for_socket_input_after("handshake after non-resumable close", prior_inputs, |v| {
                v["op"] == 2 || v["op"] == 6
            })
            .await?;
        ensure!(
            handshake["op"] == 2,
            "{cause} must send IDENTIFY, got opcode {}",
            handshake["op"]
        );
        before_ready_tx
            .send(vec![event(41, 0)])
            .expect("fixture accepts a pre-READY frame");
        // A new READY restores this binding but must not clear interaction claims.
        run.fixture.enqueue_socket(first).await;
        run.fixture.enqueue_socket(event(42, 0)).await;
        let reply = run
            .fixture
            .wait_for_request("native help on the replacement READY", |r| {
                has_callback(r, 42)
            })
            .await?;
        assert_eq!(reply.body["data"]["flags"], 64);
        Ok(())
    }
    .await;
    let requests = run.cleanup().await;
    result?;
    let requests = requests?;
    assert_eq!(
        callbacks(&requests).len(),
        2,
        "pre-READY callback or repeated effect after {cause}"
    );
    assert_eq!(requests.iter().filter(|r| has_callback(r, 40)).count(), 1);
    assert!(rpc_audit(&root.path().join("rpc-audit.jsonl"), true)?.is_empty());
    Ok(())
}

#[test]
fn discord_help_binding_requires_exact_ids_and_a_nonempty_channel_allowlist() {
    use soulsteads_messaging::config::validate_connector_access;
    let env = Default::default();
    assert!(validate_connector_access(&json!({"discord": config(true)}), &env).is_ok());
    for channels in [Value::Null, json!([])] {
        let mut invalid = config(true);
        invalid["allowedChannels"] = channels;
        assert!(validate_connector_access(&json!({"discord": invalid}), &env).is_err());
    }
    for id in [
        json!(73001),
        json!("073001"),
        json!("0"),
        json!("18446744073709551616"),
    ] {
        let mut invalid = config(true);
        invalid["nativeHelp"]["commandId"] = id;
        assert!(validate_connector_access(&json!({"discord": invalid}), &env).is_err());
    }
}
