use axum::{Json, Router, extract::State, http::Uri};
use serde_json::{Value, json};
use soulsteads_messaging::{
    connectors::http::{Platform, PlatformSink},
    runtime::{Event, Sink},
    tools::TurnPresenter,
};
use std::sync::Arc;
use tokio::sync::Mutex;

const ATTACK_LIKE_LITERAL: &str = "<@U123> ``` *literal* & value";

async fn receive(
    State(bodies): State<Arc<Mutex<Vec<Value>>>>,
    uri: Uri,
    Json(mut body): Json<Value>,
) -> Json<Value> {
    let mut bodies = bodies.lock().await;
    let seq = bodies.len() + 1;
    body["fixture_path"] = json!(uri.path());
    bodies.push(body);
    Json(json!({"ok":true,"id":format!("post{seq}"),"ts":format!("1700000000.{seq:06}")}))
}

async fn replay(platform: &str, options: Value, updates: &[Value]) -> Vec<Value> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let router = Router::new().fallback(receive).with_state(bodies.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut event = Event::web("user", "hello");
    event.platform = platform.into();
    event.room = "channel".into();
    event.thread = "1700000000.000000".into();
    let sink = PlatformSink::new(
        Platform::new(platform, &url, "fixture", "bot", "agent"),
        event,
    );
    let mut presenter = TurnPresenter::new(options, platform, Value::Null);
    for update in updates {
        for notice in presenter.update(update) {
            sink.emit(notice).await.unwrap();
        }
    }
    sink.emit(json!({"type":"response","text":"agent reply"}))
        .await
        .unwrap();
    server.abort();
    let result = bodies.lock().await.clone();
    result
}

async fn normal_call(platform: &str) -> Vec<Value> {
    replay(platform, json!({"mode":"events","showArguments":true,"showOutputFor":["shell"]}), &[
        json!({"sessionUpdate":"tool_call","toolCallId":"call1","title":"shell","status":"in_progress","rawInput":{"command":ATTACK_LIKE_LITERAL}}),
        json!({"sessionUpdate":"tool_call_update","toolCallId":"call1","status":"completed","rawOutput":{"output":ATTACK_LIKE_LITERAL}}),
    ]).await
}

#[tokio::test]
async fn slack_tool_activity_uses_literal_blocks_and_updates_the_original_thread_post() {
    let bodies = normal_call("slack").await;
    assert_eq!(bodies[0]["thread_ts"], "1700000000.000000");
    assert_eq!(bodies[1]["ts"], "1700000000.000001");
    assert_eq!(
        bodies[0]["blocks"][0]["elements"][0]["elements"][0]["text"],
        "Running · shell"
    );
    assert_eq!(
        bodies[1]["blocks"][0]["elements"][0]["elements"][0]["text"],
        "Completed · shell"
    );
    assert_eq!(
        bodies[2]["blocks"][0]["elements"][1]["type"],
        "rich_text_preformatted"
    );
    assert_eq!(
        bodies[2]["blocks"][0]["elements"][1]["elements"][0]["text"],
        ATTACK_LIKE_LITERAL
    );
    assert_eq!(bodies[2]["thread_ts"], "1700000000.000000");
    assert_eq!(bodies[3]["text"], "agent reply");
    assert!(bodies[3].get("blocks").is_none());
}

#[tokio::test]
async fn discord_tool_notices_update_in_place_and_suppress_mentions() {
    let bodies = normal_call("discord").await;
    assert_eq!(bodies.len(), 4);
    assert!(
        bodies[0]["content"]
            .as_str()
            .unwrap()
            .starts_with("Running · shell\n")
    );
    assert!(
        bodies[1]["content"]
            .as_str()
            .unwrap()
            .starts_with("Completed · shell\n")
    );
    assert!(
        bodies[1]["fixture_path"]
            .as_str()
            .unwrap()
            .ends_with("/channels/channel/messages/post1")
    );
    let output = bodies[2]["content"].as_str().unwrap();
    assert!(output.starts_with("Output · shell\n```\n"));
    assert_eq!(output.matches("```").count(), 2);
    assert!(output.contains("<@U123>") && output.contains("*literal*"));
    assert_eq!(bodies[2]["allowed_mentions"], json!({"parse":[]}));
    assert_eq!(bodies[3]["content"], "agent reply");
}

#[tokio::test]
async fn mattermost_tool_activity_preserves_literal_output_and_updates_the_original_post() {
    let bodies = normal_call("mattermost").await;
    assert_eq!(bodies[0]["root_id"], "1700000000.000000");
    assert!(
        bodies[0]["message"]
            .as_str()
            .unwrap()
            .starts_with("Running · shell\n")
    );
    assert!(
        bodies[1]["message"]
            .as_str()
            .unwrap()
            .starts_with("Completed · shell\n")
    );
    assert_eq!(
        bodies[2]["message"],
        format!("Output · shell\n\n    {ATTACK_LIKE_LITERAL}")
    );
    assert_eq!(bodies[2]["root_id"], "1700000000.000000");
    assert_eq!(bodies[3]["message"], "agent reply");
}

#[tokio::test]
async fn aggregate_pages_render_natively_and_retain_terminal_status() {
    let updates = [
        json!({"sessionUpdate":"tool_call","toolCallId":"a","title":"shell","status":"in_progress","rawInput":{"command":"secret arg"}}),
        json!({"sessionUpdate":"tool_call","toolCallId":"b","title":"read_file","status":"in_progress","rawInput":{"path":"README.md"}}),
        json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"failed"}),
        json!({"sessionUpdate":"tool_call_update","toolCallId":"b","status":"completed"}),
    ];
    for (mode, expected) in [
        ("status", "Working"),
        ("trace", "Tool trace"),
        ("hermes", "Tool activity"),
    ] {
        for platform in ["slack", "mattermost"] {
            let bodies = replay(
                platform,
                json!({"mode":mode,"showArguments":false,"showOutputFor":[]}),
                &updates,
            )
            .await;
            assert_eq!(bodies.len(), 5, "{platform} {mode}");
            let text = |index: usize| {
                let body = &bodies[index];
                if platform == "slack" {
                    let elements = &body["blocks"][0]["elements"];
                    format!(
                        "{}\n{}",
                        elements[0]["elements"][0]["text"].as_str().unwrap(),
                        elements[1]["elements"][0]["text"]
                            .as_str()
                            .unwrap_or_default()
                    )
                } else {
                    body["message"].as_str().unwrap().to_owned()
                }
            };
            assert!(
                text(0).starts_with(expected),
                "{platform} {mode}: {}",
                text(0)
            );
            assert!(
                !serde_json::to_string(&bodies)
                    .unwrap()
                    .contains("secret arg")
            );
            let final_view = text(3);
            if mode == "status" {
                assert!(final_view.starts_with("Completed: 2 tools"), "{final_view}");
                assert!(!final_view.contains("Current:"), "{final_view}");
            } else {
                assert!(final_view.contains("(completed)"), "{final_view}");
                assert!(
                    final_view.contains("Failed") && final_view.contains("Completed"),
                    "{final_view}"
                );
            }
            if platform == "slack" {
                assert_eq!(bodies[0]["thread_ts"], "1700000000.000000");
                assert_eq!(bodies[3]["ts"], "1700000000.000001");
            } else {
                assert_eq!(bodies[0]["root_id"], "1700000000.000000");
                assert!(bodies[3].get("root_id").is_none());
            }
        }
    }
}

#[tokio::test]
async fn trace_pages_update_their_own_posts_and_keep_visible_arguments_literal() {
    let updates = [
        json!({"sessionUpdate":"tool_call","toolCallId":"a","title":"shell","status":"completed","rawInput":{"command":ATTACK_LIKE_LITERAL}}),
        json!({"sessionUpdate":"tool_call","toolCallId":"b","title":"read","status":"in_progress","rawInput":{"path":"README.md"}}),
        json!({"sessionUpdate":"tool_call_update","toolCallId":"b","status":"completed"}),
    ];
    for platform in ["slack", "mattermost"] {
        let bodies = replay(
            platform,
            json!({"mode":"trace","maxTraceEntries":1,"showArguments":true,"showOutputFor":[]}),
            &updates,
        )
        .await;
        assert_eq!(bodies.len(), 6, "{platform}");
        let heading = |i: usize| {
            let body = &bodies[i];
            body["text"]
                .as_str()
                .or_else(|| body["message"].as_str())
                .unwrap()
        };
        assert!(heading(1).starts_with("Tool trace (part 1/2, continued)"));
        assert!(heading(2).starts_with("Tool trace (part 2/2, working)"));
        assert!(heading(3).starts_with("Tool trace (part 1/2, continued)"));
        assert!(heading(4).starts_with("Tool trace (part 2/2, completed)"));
        if platform == "slack" {
            assert_eq!(bodies[1]["ts"], "1700000000.000001");
            assert_eq!(bodies[3]["ts"], "1700000000.000001");
            assert_eq!(bodies[4]["ts"], "1700000000.000003");
            let code = &bodies[1]["blocks"][0]["elements"][1];
            assert_eq!(code["type"], "rich_text_preformatted");
            assert!(
                code["elements"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains(ATTACK_LIKE_LITERAL)
            );
        } else {
            assert!(
                bodies[1]["fixture_path"]
                    .as_str()
                    .unwrap()
                    .ends_with("/posts/post1/patch")
            );
            assert!(
                bodies[4]["fixture_path"]
                    .as_str()
                    .unwrap()
                    .ends_with("/posts/post3/patch")
            );
            assert!(heading(1).contains(&format!(
                "\n    Completed · shell  {{\"command\":\"{ATTACK_LIKE_LITERAL}\"}}"
            )));
        }
    }
}

#[tokio::test]
async fn distinct_calls_with_a_shared_output_prefix_are_not_deduplicated() {
    let prefix = format!("  {}", "x".repeat(110));
    let updates = [
        json!({"sessionUpdate":"tool_call","toolCallId":"a","title":"shell","status":"in_progress","rawInput":{"command":"hidden"}}),
        json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed","rawOutput":{"output":format!("{prefix} first")}}),
        json!({"sessionUpdate":"tool_call","toolCallId":"b","title":"shell","status":"in_progress"}),
        json!({"sessionUpdate":"tool_call_update","toolCallId":"b","status":"completed","rawOutput":{"output":format!("{prefix} second")}}),
    ];
    for platform in ["slack", "mattermost"] {
        let bodies = replay(
            platform,
            json!({"showCalls":false,"showOutputFor":["shell"]}),
            &updates,
        )
        .await;
        assert_eq!(bodies.len(), 3, "{platform}");
        for (body, suffix) in bodies.iter().zip(["first", "second"]) {
            let literal = if platform == "slack" {
                body["blocks"][0]["elements"][1]["elements"][0]["text"]
                    .as_str()
                    .unwrap()
            } else {
                body["message"]
                    .as_str()
                    .unwrap()
                    .strip_prefix("Output · shell\n\n    ")
                    .unwrap()
            };
            assert_eq!(literal, format!("{prefix} {suffix}"));
        }
    }
}
