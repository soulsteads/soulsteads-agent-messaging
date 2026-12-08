use axum::{Json, Router, extract::State};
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
    Json(body): Json<Value>,
) -> Json<Value> {
    bodies.lock().await.push(body);
    Json(json!({"ok":true,"id":"post1","ts":"1700000000.000001"}))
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
