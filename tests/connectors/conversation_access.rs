//! Live loopback WebSocket/HTTP coverage with a local, no-model ACP child.
use super::*;

const PARENT: &str = "100000000000000001";
const THREAD: &str = "100000000000000002";
const OTHER: &str = "100000000000000003";
const DM: &str = "100000000000000004";
const GUILD: &str = "100000000000000005";

fn discord_event(id: u64, room: &str, guild: Option<&str>, user: &str) -> Value {
    let mut wire = discord_wire("!oc fixture request", id);
    wire["d"]["channel_id"] = json!(room);
    wire["d"]["author"]["id"] = json!(user);
    if let Some(guild) = guild {
        wire["d"]["guild_id"] = json!(guild);
    } else {
        wire["d"].as_object_mut().unwrap().remove("guild_id");
    }
    wire
}

fn slack_event(id: u64, room: &str, kind: &str, user: &str) -> Value {
    let mut wire = slack_wire("!oc fixture request", id);
    let event = &mut wire["payload"]["event"];
    event["channel"] = json!(room);
    event["user"] = json!(user);
    match kind {
        "file_share" | "im" | "channel" => {
            event["type"] = json!("message");
            event["channel_type"] = json!(if kind == "channel" { "channel" } else { "im" });
            if kind == "file_share" {
                event["subtype"] = json!("file_share");
                event["files"] = json!([{"id":"FTEST"}]);
            }
        }
        "app_mention" => {}
        _ => unreachable!(),
    }
    wire
}

async fn exercise(kind: &str, settings: Value, events: Vec<(Value, bool)>) -> Result<()> {
    let case = PROTOCOLS.iter().find(|case| case.kind == kind).unwrap();
    let (mut run, root) =
        RunningReplay::start_with_fixture(case, false, false, None, Some((settings, 0)), false).await?;
    let mut expected_count = 0;
    let mut expected_destinations = Vec::new();
    let identity = if kind == "slack" { "UBOT" } else { "BOT" };
    let platform = Platform::new(kind, &run.fixture.base, "fixture-token", identity, "");
    for (event, admitted) in events {
        assert_eq!(
            platform.prepare(&run.bridge, &event).await?.is_some(),
            admitted,
            "{kind}: wrong transport admission"
        );
        let seq = event["s"].as_u64();
        let envelope = event["envelope_id"].as_str().map(str::to_owned);
        let destination = if kind == "slack" {
            event["payload"]["event"]["channel"].as_str()
        } else {
            event["d"]["channel_id"].as_str()
        }
        .unwrap()
        .to_owned();

        run.fixture.enqueue_socket(event).await;
        if let Some(envelope) = envelope {
            // Even refused Slack envelopes must be acknowledged (no retries).
            run.fixture
                .wait_for_socket_input("Slack envelope acknowledgement", |value| {
                    value["envelope_id"] == envelope
                })
                .await?;
        } else if let Some(seq) = seq {
            // A heartbeat request queued next proves Discord consumed the event.
            run.fixture.enqueue_socket(json!({"op":1})).await;
            run.fixture
                .wait_for_socket_input("Discord event sequence acknowledgement", |value| {
                    value["op"] == 1 && value["d"] == seq
                })
                .await?;
            run.fixture.enqueue_socket(json!({"op":11})).await;
        }

        if admitted {
            expected_count += 1;
            expected_destinations.push(destination.clone());
            run.fixture
                .wait_for_request("fixture backend reply", |request| {
                    request.method == "POST"
                        && is_output(case, request)
                        && output_text(case, request) == Some("hello world")
                        && if kind == "slack" {
                            request.body["channel"] == destination
                        } else {
                            request.path == format!("/api/v10/channels/{destination}/messages")
                        }
                })
                .await?;
        }
    }
    let requests = run.cleanup().await?;
    let rows = rpc_audit(&root.path().join("rpc-audit.jsonl"), expected_count == 0)?;
    assert_eq!(
        rows.iter()
            .filter(|row| row["method"] == "session/prompt")
            .count(),
        expected_count,
        "{kind}: wrong ACP prompt count"
    );
    let destinations: Vec<_> = requests
        .iter()
        .filter(|request| is_output(case, request))
        .map(|request| {
            if kind == "slack" {
                request.body["channel"].as_str().unwrap()
            } else {
                request
                    .path
                    .trim_start_matches("/api/v10/channels/")
                    .trim_end_matches("/messages")
            }
        })
        .collect();
    assert_eq!(
        destinations, expected_destinations,
        "{kind}: unexpected reply routes"
    );
    Ok(())
}

#[tokio::test]
async fn slack_channel_only_accepts_allowed_users_and_acks_refused_event_variants() -> Result<()> {
    exercise(
        "slack",
        json!({"enabled":true,"allowedUsers":["human"],"allowedChannels":["CALLOWED"],"allowDirectMessages":false}),
        vec![
            (slack_event(1, "DDIRECT", "im", "human"), false),
            (slack_event(2, "DDIRECT", "app_mention", "human"), false),
            (slack_event(3, "DDIRECT", "file_share", "human"), false),
            // channel_type alone also identifies a DM.
            (slack_event(4, "CALLOWED", "im", "human"), false),
            (slack_event(5, "COTHER", "app_mention", "human"), false),
            (slack_event(6, "CALLOWED", "app_mention", "other"), false),
            (slack_event(7, "CALLOWED", "channel", "human"), true),
        ],
    )
    .await
}

#[tokio::test]
async fn omitted_slack_dm_policy_preserves_allowed_dm_access() -> Result<()> {
    exercise(
        "slack",
        json!({"enabled":true,"allowedUsers":["human"],"allowedChannels":["CALLOWED"]}),
        vec![(slack_event(1, "DDIRECT", "im", "human"), true)],
    )
    .await
}

#[tokio::test]
async fn discord_allowlist_matches_only_explicit_server_channel_or_thread_ids() -> Result<()> {
    exercise(
        "discord",
        json!({"enabled":true,"allowedUsers":["human"],"allowedChannels":[PARENT]}),
        vec![
            (discord_event(2, OTHER, Some(GUILD), "human"), false),
            (discord_event(3, PARENT, Some(GUILD), "other"), false),
            (discord_event(4, THREAD, Some(GUILD), "human"), false),
            (discord_event(5, DM, None, "human"), false),
            (discord_event(6, PARENT, Some(GUILD), "human"), true),
        ],
    )
    .await?;
    exercise(
        "discord",
        json!({"enabled":true,"allowedUsers":["human"],"allowedChannels":[THREAD, DM]}),
        vec![
            (discord_event(2, DM, None, "human"), false),
            (discord_event(3, PARENT, Some(GUILD), "human"), false),
            (discord_event(4, THREAD, Some(GUILD), "human"), true),
        ],
    )
    .await
}

#[tokio::test]
async fn discord_explicit_empty_list_denies_all_but_omitted_list_preserves_access() -> Result<()> {
    exercise(
        "discord",
        json!({"enabled":true,"allowedUsers":["human"],"allowedChannels":[]}),
        vec![(discord_event(2, PARENT, Some(GUILD), "human"), false)],
    )
    .await?;
    exercise(
        "discord",
        json!({"enabled":true,"allowedUsers":["human"]}),
        vec![(discord_event(2, DM, None, "human"), true)],
    )
    .await
}

#[tokio::test]
async fn discord_rate_limited_prompt_gets_existing_reply_with_or_without_channel_policy()
-> Result<()> {
    let case = PROTOCOLS
        .iter()
        .find(|case| case.kind == "discord")
        .unwrap();
    for restricted in [false, true] {
        let mut settings = json!({"enabled":true,"allowedUsers":["human"]});
        if restricted {
            settings["allowedChannels"] = json!([PARENT]);
        }
        let (mut run, root) =
            RunningReplay::start_with_fixture(case, false, false, None, Some((settings, 60)), false)
                .await?;
        run.fixture
            .enqueue_socket(discord_event(10, PARENT, Some(GUILD), "human"))
            .await;
        let first = run
            .fixture
            .wait_for_request("first Discord reply", |request| {
                is_output(case, request) && output_text(case, request) == Some("hello world")
            })
            .await?;
        assert_eq!(first.body["message_reference"]["message_id"], "discord-10");
        if restricted {
            run.fixture
                .enqueue_socket(discord_event(11, OTHER, Some(GUILD), "human"))
                .await;
        }
        run.fixture
            .enqueue_socket(discord_event(12, PARENT, Some(GUILD), "human"))
            .await;
        let throttled = run
            .fixture
            .wait_for_request("Discord cooldown reply", |request| {
                is_output(case, request)
                    && output_text(case, request)
                        == Some("Please wait a moment before sending again.")
            })
            .await?;
        assert_eq!(
            throttled.path,
            format!("/api/v10/channels/{PARENT}/messages")
        );
        assert_eq!(
            throttled.body["message_reference"]["message_id"],
            "discord-12"
        );
        let output_count = run
            .cleanup()
            .await?
            .iter()
            .filter(|request| is_output(case, request))
            .count();
        assert_eq!(
            output_count, 2,
            "cooldown must not reply to the unlisted channel"
        );
        let prompts = rpc_audit(&root.path().join("rpc-audit.jsonl"), false)?
            .iter()
            .filter(|row| row["method"] == "session/prompt")
            .count();
        assert_eq!(prompts, 1, "cooldown must not invoke ACP again");
    }
    Ok(())
}
