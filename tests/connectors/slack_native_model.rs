use super::*;

#[tokio::test]
async fn slack_native_model_reads_live_selection_and_preserves_its_variant() -> Result<()> {
    let case = ProtocolCase {
        verified_slack: true,
        ..PROTOCOLS[2]
    };
    let settings = json!({"allowedChannels":[CHANNEL],"allowedUsers":[ACTOR],
        "threadIsolation":true,"nativeModels":true});
    let (mut run, root) = RunningReplay::start_with_backend(
        &case,
        false,
        false,
        None,
        Some((settings, 0)),
        true,
        false,
    )
    .await?;
    let ledger = root.path().join("native-state.json");
    let result: Result<()> = async {
        acknowledge(&run, model_command("/models", 501)).await?;
        let seed = run.fixture.wait_for_request("seed the live native session", |r| {
            r.path.ends_with("chat.postMessage") && r.body["text"].as_str().is_some_and(|text|text.contains("fixture/fake"))
        }).await?;
        acknowledge(&run, model_command("!model", 502)).await?;
        let menu = ephemeral_after(&run, seed.ordinal).await?;
        assert!(menu.body["text"].as_str().unwrap().contains("Current model: fake"));
        let block = &menu.body["blocks"][1];
        let select = &block["elements"][0];
        let alt = select["options"].as_array().context("missing live models")?.iter()
            .find(|row| row["text"]["text"] == "alt").context("missing alternative model")?;
        let initial: Value = serde_json::from_slice(&std::fs::read(&ledger)?)?;
        let session = initial["sessions"].as_object().context("missing native sessions")?.keys().next().context("missing session ID")?;
        let manual = json!({"providerID":"fixture","id":"alt","variant":"high"});
        std::fs::write(root.path().join("native-model-manual.json"), json!({"session":session,"model":manual}).to_string())?;
        acknowledge(&run, json!({"envelope_id":"pick-current-alt","type":"interactive",
            "payload":{"type":"block_actions","api_app_id":"AFIXTURE","team":{"id":SLACK_TEAM},
            "user":{"id":ACTOR},"channel":{"id":CHANNEL},
            "container":{"type":"message","channel_id":CHANNEL,"message_ts":format!("1740000003.{:06}",menu.ordinal),"is_ephemeral":true},
            "actions":[{"type":"static_select","action_id":select["action_id"],"block_id":block["block_id"],"selected_option":alt}]}})).await?;
        let outcome = ephemeral_after(&run, menu.ordinal).await?;
        ensure!(outcome.body["text"] == "Current model: alt.", "selecting the already-current backend model was not a no-op: {}", outcome.body["text"]);
        acknowledge(&run, model_command("!model", 503)).await?;
        let reopened = ephemeral_after(&run, outcome.ordinal).await?;
        assert!(reopened.body["text"].as_str().unwrap().contains("Current model: alt"));
        let after: Value = serde_json::from_slice(&std::fs::read(&ledger)?)?;
        assert_eq!(after["sessions"].as_object().unwrap().len(), 1);
        assert_eq!(after["sessions"][session]["submissions"], 0);
        assert_eq!(after["sessions"][session]["info"]["model"], manual);

        // Opening a picker must refresh independently of a previous click.
        let changed = json!({"providerID":"fixture","id":"fake","variant":"default"});
        std::fs::write(root.path().join("native-model-manual.json"), json!({"session":session,"model":changed}).to_string())?;
        acknowledge(&run, model_command("!model", 504)).await?;
        let refreshed = ephemeral_after(&run, reopened.ordinal).await?;
        assert!(refreshed.body["text"].as_str().unwrap().contains("Current model: fake"));
        assert!(!root.path().join("native-model-writes.jsonl").exists());
        Ok(())
    }.await;
    let cleanup = run.cleanup().await;
    result?;
    cleanup?;
    Ok(())
}

fn model_command(command: &str, id: u64) -> Value {
    let mut envelope = slack_wire(command, id);
    envelope["payload"]["api_app_id"] = json!("AFIXTURE");
    envelope["payload"]["event"]["channel"] = json!(CHANNEL);
    envelope["payload"]["event"]["user"] = json!(ACTOR);
    envelope
}

async fn ephemeral_after(run: &RunningReplay, ordinal: usize) -> Result<RecordedRequest> {
    let reply = run
        .fixture
        .wait_for_request("private Slack model reply", |request| {
            request.ordinal > ordinal && request.path.ends_with("chat.postEphemeral")
        })
        .await?;
    assert_eq!(reply.body["user"], ACTOR);
    assert_eq!(reply.body["channel"], CHANNEL);
    assert_eq!(reply.body["thread_ts"], SLACK_THREAD);
    Ok(reply)
}

#[tokio::test]
async fn slack_native_model_is_private_scoped_and_single_use() -> Result<()> {
    let case = ProtocolCase {
        verified_slack: true,
        ..PROTOCOLS[2]
    };
    let options = json!([{"id":"model","category":"model","currentValue":"one",
        "options":[{"value":"one","name":"Model One"},{"value":"two","name":"Model Two"}]}]);
    let settings = json!({"allowedChannels":[CHANNEL],"allowedUsers":[ACTOR,"UALLOWED"],
        "threadIsolation":true,"nativeModels":true});
    let (mut run, root) = RunningReplay::start_with_fixture(
        &case,
        false,
        false,
        Some(options),
        Some((settings, 0)),
        false,
    )
    .await?;
    let audit = root.path().join("rpc-audit.jsonl");
    let result: Result<()> = async {
        acknowledge(&run, model_command("/models", 200)).await?;
        let seed = run.fixture.wait_for_request("seed the thread's existing session", |request| {
            request.path.ends_with("chat.postMessage") && request.body["text"].as_str().is_some_and(|text| text.contains("Model One"))
        }).await?;
        acknowledge(&run, model_command("!model", 201)).await?;
        let menu = ephemeral_after(&run, seed.ordinal).await?;
        assert!(menu.body["text"].as_str().unwrap().contains("Current model: Model One"));
        let block = &menu.body["blocks"][1];
        let select = &block["elements"][0];
        assert_eq!(select["type"], "static_select");
        let rows = select["options"].as_array().context("Slack picker has no choices")?;
        assert_eq!(rows[0]["text"]["text"], "✓ Model One");
        assert_eq!(rows[1]["text"]["text"], "Model Two");
        assert!(rows[1]["value"].as_str().is_some_and(|id| id.starts_with("sm:") && !id.contains("two")));
        let click = json!({"envelope_id":"pick","type":"interactive","accepts_response_payload":false,
            "payload":{"type":"block_actions","api_app_id":"AFIXTURE","team":{"id":SLACK_TEAM},
            "user":{"id":ACTOR},"channel":{"id":CHANNEL},
            "container":{"type":"message","channel_id":CHANNEL,"message_ts":format!("1740000003.{:06}", menu.ordinal),"is_ephemeral":true},
            "actions":[{"type":"static_select","action_id":select["action_id"],"block_id":block["block_id"],"selected_option":rows[1]}]}});
        for (index, (path, field)) in [
            ("/payload/user/id", json!("UALLOWED")),
            ("/payload/container/message_ts", json!("1740000003.999999")),
            ("/payload/container/is_ephemeral", json!(false)),
            ("/payload/actions/0/block_id", json!(block["block_id"].as_str().unwrap().replace(SLACK_THREAD, "1740000000.000099"))),
            ("/payload/api_app_id", json!("AOTHER")),
            ("/payload/team/id", json!("TOTHER")),
        ].into_iter().enumerate() {
            let id = format!("rejected-pick-{index}");
            let mut rejected = click.clone();
            rejected["envelope_id"] = json!(id);
            *rejected.pointer_mut(path).unwrap() = field;
            assert_eq!(acknowledge(&run, rejected).await?, json!({"envelope_id":id}));
        }
        assert!(!rpc_audit(&audit, false)?.iter().any(|r| r["method"] == "session/set_config_option"));
        assert_eq!(acknowledge(&run, click.clone()).await?, json!({"envelope_id":"pick"}));
        let confirmed = ephemeral_after(&run, menu.ordinal).await?;
        assert!(confirmed.body["text"].as_str().unwrap().contains("Model selected") && confirmed.body["text"].as_str().unwrap().contains("Model Two"));
        let mut repeat = click;
        repeat["envelope_id"] = json!("repeat-pick");
        acknowledge(&run, repeat).await?;
        let mut retry_open = model_command("!model", 201);
        retry_open["envelope_id"] = json!("retried-opener");
        acknowledge(&run, retry_open).await?;
        acknowledge(&run, model_command("!model", 202)).await?;
        let reopened = ephemeral_after(&run, confirmed.ordinal).await?;
        assert!(reopened.body["text"].as_str().unwrap().contains("Current model: Model Two"));
        assert_ne!(reopened.body["blocks"][1]["block_id"], block["block_id"]);
        Ok(())
    }.await;
    let calls = run.cleanup().await;
    result?;
    let calls = calls?;
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.path.ends_with("chat.postEphemeral"))
            .count(),
        3
    );
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.path.ends_with("chat.postMessage"))
            .count(),
        1
    );
    let requests = rpc_audit(&audit, false)?;
    assert_eq!(
        requests
            .iter()
            .filter(|r| r["method"] == "session/new")
            .count(),
        1
    );
    assert!(requests.iter().all(|r| r["method"] != "session/prompt"));
    let setters: Vec<_> = requests
        .iter()
        .filter(|r| r["method"] == "session/set_config_option")
        .collect();
    assert_eq!(setters.len(), 1);
    assert_eq!(setters[0]["params"]["value"], "two");
    Ok(())
}

#[tokio::test]
async fn slack_native_model_does_not_open_a_backend_for_an_empty_thread() -> Result<()> {
    let case = ProtocolCase {
        verified_slack: true,
        ..PROTOCOLS[2]
    };
    let settings = json!({"allowedChannels":[CHANNEL],"allowedUsers":[ACTOR],
        "threadIsolation":true,"nativeModels":true});
    let (mut run, root) =
        RunningReplay::start_with_fixture(&case, false, false, None, Some((settings, 0)), false)
            .await?;
    let result: Result<()> = async {
        acknowledge(&run, model_command("!model", 300)).await?;
        let unavailable = ephemeral_after(&run, 0).await?;
        assert!(
            unavailable.body["text"]
                .as_str()
                .unwrap()
                .contains("No model settings are available")
        );
        assert!(unavailable.body["blocks"].is_null());
        Ok(())
    }
    .await;
    let calls = run.cleanup().await;
    result?;
    assert!(
        !calls?
            .iter()
            .any(|call| call.path.ends_with("chat.postMessage"))
    );
    assert!(rpc_audit(&root.path().join("rpc-audit.jsonl"), true)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn slack_native_model_is_opt_in_and_needs_a_verified_app() -> Result<()> {
    for (verified_slack, native_models, isolation) in [
        (true, false, true),
        (false, true, true),
        (true, true, false),
    ] {
        let case = ProtocolCase {
            verified_slack,
            ..PROTOCOLS[2]
        };
        let options = json!([{"id":"model","category":"model","currentValue":"one",
            "options":[{"value":"one","name":"Model One"}]}]);
        let settings = json!({"allowedChannels":[CHANNEL],"allowedUsers":[ACTOR],
            "threadIsolation":isolation,"nativeModels":native_models});
        let (mut run, _root) = RunningReplay::start_with_fixture(
            &case,
            false,
            false,
            Some(options),
            Some((settings, 0)),
            false,
        )
        .await?;
        let result: Result<()> = async {
            acknowledge(&run, model_command("!model", 301)).await?;
            run.fixture
                .wait_for_request("existing text model list", |request| {
                    request.path.ends_with("chat.postMessage")
                        && request.body["text"]
                            .as_str()
                            .is_some_and(|text| text.contains("Model One"))
                })
                .await?;
            Ok(())
        }
        .await;
        let calls = run.cleanup().await;
        result?;
        assert!(
            !calls?
                .iter()
                .any(|call| call.path.ends_with("chat.postEphemeral"))
        );
    }
    Ok(())
}
