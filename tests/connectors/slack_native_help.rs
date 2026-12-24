use super::*;

const CHANNEL: &str = "CFIXTURE";
const ACTOR: &str = "UFIXTURE";

#[path = "slack_native_model.rs"]
mod model;

fn slash(envelope: &str, trigger: &str) -> Value {
    json!({
        "type":"slash_commands", "envelope_id":envelope, "accepts_response_payload":true,
        "payload":{
            "team_id":SLACK_TEAM, "channel_id":CHANNEL, "user_id":ACTOR,
            "command":"/messaging_help", "text":"", "trigger_id":trigger,
            "response_url":"https://example.invalid/unused-fixture"
        }
    })
}

async fn acknowledge(run: &RunningReplay, event: Value) -> Result<Value> {
    let id = event["envelope_id"].as_str().unwrap().to_owned();
    run.fixture.enqueue_socket(event).await;
    run.fixture
        .wait_for_socket_input(&format!("Slack acknowledgement for {id}"), |frame| {
            frame["envelope_id"] == id
        })
        .await
}

async fn start(
    verified_slack: bool,
    channel_allowed: bool,
) -> Result<(RunningReplay, tempfile::TempDir)> {
    let case = ProtocolCase {
        verified_slack,
        ..PROTOCOLS[2]
    };
    assert_eq!(case.kind, "slack");
    let settings = json!({
        "allowedChannels": if channel_allowed { vec![CHANNEL, "DFIXTURE", "GFIXTURE"] } else { vec![] },
        "allowDirectMessages": true,
        "allowedUsers":[ACTOR,"UIGNORED","UBOT"], "ignoreUsers":["UIGNORED"]
    });
    RunningReplay::start_with_fixture(&case, false, false, None, Some((settings, 0)), false).await
}

fn no_turn(root: &Path, requests: &[RecordedRequest]) -> Result<()> {
    assert!(
        requests.iter().all(|request| matches!(
            request.path.rsplit('/').next(),
            Some("auth.test" | "bots.info" | "apps.connections.open")
        )),
        "slash help must not make outbound Web API calls"
    );
    assert!(rpc_audit(&root.join("rpc-audit.jsonl"), true)?.is_empty());
    Ok(())
}

fn assert_private_help(frame: &Value) -> Result<()> {
    ensure!(
        frame["payload"]["response_type"] == "ephemeral",
        "Slack help must be ephemeral, got {frame}"
    );
    let text = frame["payload"]["text"]
        .as_str()
        .context("Slack help has no text")?;
    for command in ["!help", "!status", "!backend", "!bridge-config", "!model"] {
        assert!(text.contains(command), "{text}");
    }
    Ok(())
}

#[tokio::test]
async fn slack_native_help_replies_privately_only_in_the_verified_channel() -> Result<()> {
    let (mut run, root) = start(true, true).await?;
    let result: Result<()> = async {
        let valid = slash("valid", "fixture-trigger-1");
        for (n, (path, value)) in [
            ("/payload/team_id", json!("TOTHER")),
            ("/payload/channel_id", json!("COTHER")),
            ("/payload/channel_id", json!("DFIXTURE")),
            ("/payload/channel_id", json!("GFIXTURE")),
            ("/payload/user_id", json!("UOTHER")),
            ("/payload/user_id", json!("UIGNORED")),
            ("/payload/user_id", json!("UBOT")),
            ("/payload/command", json!("/help")),
            ("/payload/text", json!(" !model other")),
            ("/payload/trigger_id", json!("")),
            ("/accepts_response_payload", json!(false)),
        ]
        .into_iter()
        .enumerate()
        {
            let id = format!("rejected-{n}");
            let mut rejected = valid.clone();
            rejected["envelope_id"] = json!(&id);
            *rejected.pointer_mut(path).unwrap() = value;
            assert_eq!(
                acknowledge(&run, rejected).await?,
                json!({"envelope_id":id})
            );
        }
        for (name, value) in [
            ("api_app_id", json!("AOTHER")),
            ("thread_ts", json!(SLACK_THREAD)),
            ("is_enterprise_install", json!(true)),
        ] {
            let mut rejected = slash(name, "fixture-trigger-1");
            rejected["payload"][name] = value;
            assert_eq!(
                acknowledge(&run, rejected).await?,
                json!({"envelope_id":name})
            );
        }
        assert_private_help(&acknowledge(&run, valid).await?)?;
        // Slack may change the envelope ID on retry. Reconnect must not
        // clear the already handled invocation on this service run.
        run.fixture.enqueue_frame(Message::Close(None)).await;
        let replay = acknowledge(&run, slash("retried", "fixture-trigger-1")).await?;
        assert_eq!(replay, json!({"envelope_id":"retried"}));
        let mut fresh = slash("fresh", "fixture-trigger-2");
        fresh["payload"]["api_app_id"] = json!("AFIXTURE");
        assert_private_help(&acknowledge(&run, fresh).await?)?;
        Ok(())
    }
    .await;
    let requests = run.cleanup().await;
    result?;
    let requests = requests?;
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.path.ends_with("apps.connections.open"))
            .count(),
        2
    );
    no_turn(root.path(), &requests)
}

#[tokio::test]
async fn slack_native_help_leaves_unverified_and_unlisted_installations_unchanged() -> Result<()> {
    for (verified, channel_allowed) in [(false, true), (true, false)] {
        let (mut run, root) = start(verified, channel_allowed).await?;
        let ack = acknowledge(&run, slash("scope-check", "fixture-trigger")).await;
        let requests = run.cleanup().await?;
        assert_eq!(ack?, json!({"envelope_id":"scope-check"}));
        no_turn(root.path(), &requests)?;
    }
    Ok(())
}
