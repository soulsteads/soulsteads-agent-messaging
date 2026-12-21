use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use soulsteads_messaging::{config, connectors::http::Platform, runtime::Bridge};
use std::{collections::BTreeMap, path::Path, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{Mutex, watch},
};

const CASE: &str = "TELEGRAM_RECEIPT_FIXTURE_CASE";
const UPDATE: i64 = 42;
const BOT_ID: i64 = 987654321;
const NOTICE: &str = "No matching pending approval for this request.";
const INPUT: &str = "synthetic input marker";
const FOOTER: &str = "synthetic final marker";

#[derive(Clone)]
struct Peer {
    case: String,
    sent: Arc<Mutex<Vec<String>>>,
}

async fn endpoint(
    State(peer): State<Peer>,
    uri: axum::http::Uri,
    Json(body): Json<Value>,
) -> Response {
    let result = match uri.path().rsplit('/').next().unwrap() {
        "getMe" => json!({"id":BOT_ID,"username":"bridge"}),
        "getUpdates" if body["offset"] == 0 => {
            let text = if peer.case == "notice" {
                "/approve absent-fixture-approval"
            } else {
                INPUT
            };
            json!([{"update_id":UPDATE,"message":{"message_id":5,"chat":{"id":76543210,"type":"private"},"from":{"id":87654321},"text":text}}])
        }
        "getUpdates" => {
            std::future::pending::<()>().await;
            unreachable!();
        }
        "sendMessage" => {
            let mut sent = peer.sent.lock().await;
            sent.push(body["text"].as_str().unwrap().to_owned());
            match (peer.case.as_str(), sent.len()) {
                ("missing", 1) => json!({}),
                ("malformed", 1) => json!({"message_id":"100"}),
                ("zero", 1) => json!({"message_id":0}),
                ("no-envelope", 1) => {
                    return Json(json!({"result":{"message_id":100}})).into_response();
                }
                ("lost", 2) => return "{\"ok\":".into_response(),
                _ => json!({"message_id":100 + sent.len()}),
            }
        }
        "deleteWebhook" | "sendChatAction" => json!(true),
        other => panic!("unexpected fixture method {other}"),
    };
    Json(json!({"ok":true,"result":result})).into_response()
}

async fn drive(root: &Path, stop: watch::Receiver<bool>, case: &str) {
    let root = root.join(case);
    std::fs::create_dir(&root).unwrap();
    let script = root.join("script.json");
    let audit = root.join("audit.jsonl");
    let answer = format!("{}{FOOTER}", "x".repeat(5000));
    let stop_reason = if case == "partial" {
        "cancelled"
    } else {
        "end_turn"
    };
    std::fs::write(
        &script,
        json!([{"text":answer,"stopReason":stop_reason}]).to_string(),
    )
    .unwrap();
    let cfg = config::load(&json!({
        "rateLimitSeconds":0, "sessionStorePath":root.join("store.json"),
        "acp":{"command":env!("CARGO_BIN_EXE_acp-fixture"),"args":[],"env":{"ACP_FIXTURE_MATRIX_SCRIPT":script,"ACP_FIXTURE_MATRIX_COUNTER":root.join("count"),"ACP_FIXTURE_RPC_AUDIT":audit}},
        "telegram":{"allowedUsers":["87654321"],"interactivePermissions":true}
    }).to_string(), &BTreeMap::new()).unwrap();
    let bridge = Arc::new(Bridge::new(cfg, BTreeMap::new(), root.join("sessions")).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let platform = Platform::new(
        "telegram",
        &format!("http://{}", listener.local_addr().unwrap()),
        &format!("fixture-{case}"),
        "0",
        "",
    );
    let peer = Peer {
        case: case.into(),
        sent: Arc::default(),
    };
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .fallback(post(endpoint))
                .with_state(peer.clone()),
        )
        .into_future(),
    );
    platform.run(bridge.clone(), stop).await.unwrap();
    bridge.shutdown().await.unwrap();
    server.abort();
    let sent = peer.sent.lock().await;
    if case == "notice" {
        assert_eq!(sent.as_slice(), [NOTICE]);
        assert!(!audit.exists());
    } else {
        let prompts = std::fs::read_to_string(&audit)
            .unwrap()
            .lines()
            .filter(|line| {
                serde_json::from_str::<Value>(line).unwrap()["method"] == "session/prompt"
            })
            .count();
        assert_eq!(prompts, 1);
        assert_eq!(sent.iter().filter(|text| text.contains(FOOTER)).count(), 1);
        if case == "lost" {
            // The peer saw both chunks. Losing the final response must not POST it again.
            assert_eq!(
                sent.iter()
                    .filter(|text| text.starts_with('x'))
                    .cloned()
                    .collect::<String>(),
                answer
            );
        } else if case != "partial" {
            assert_eq!(sent.len(), 2);
            assert_eq!(sent.concat(), answer);
        }
    }
}

#[tokio::test]
async fn receipt_fixture_child() {
    let Ok(case) = std::env::var(CASE) else {
        return;
    };
    let directory = tempfile::tempdir().unwrap();
    let (stop, receiver) = watch::channel(false);
    let stop_after_receipts = async {
        let mut marker = String::new();
        BufReader::new(tokio::io::stdin())
            .read_line(&mut marker)
            .await
            .unwrap();
        assert_eq!(marker, "stop\n");
        stop.send(true).unwrap();
    };
    let run = async {
        if case == "two-pollers" {
            tokio::join!(
                drive(directory.path(), receiver.clone(), "notice"),
                drive(directory.path(), receiver, "all")
            );
        } else {
            drive(directory.path(), receiver, &case).await;
        }
    };
    tokio::join!(run, stop_after_receipts);
}

async fn receipts(case: &str, handlers: usize) -> Vec<Value> {
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "receipt_fixture_child", "--nocapture"])
        .env(CASE, case)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut records = Vec::new();
        let mut returned = 0;
        while let Some(line) = lines.next_line().await.unwrap() {
            if let Ok(record) = serde_json::from_str::<Value>(&line)
                && record["component"] == "telegram_delivery"
            {
                if matches!(
                    record["stage"].as_str(),
                    Some("handler_returned" | "handler_failed")
                ) {
                    returned += 1;
                    if returned == handlers {
                        stdin.write_all(b"stop\n").await.unwrap();
                    }
                }
                records.push(record);
            }
        }
        assert!(
            child.wait().await.unwrap().success(),
            "fixture {case} failed"
        );
        assert_eq!(returned, handlers, "fixture {case} did not finish dispatch");
        records
    })
    .await
    .expect("Telegram receipt fixture exceeded its deadline")
}

fn reply_stages(records: &[Value]) -> Vec<&str> {
    records
        .iter()
        .map(|record| record["stage"].as_str().unwrap())
        .filter(|stage| stage.starts_with("reply_"))
        .collect()
}

#[tokio::test]
async fn only_completed_answers_receive_reply_receipts() {
    for case in ["notice", "partial"] {
        assert_eq!(
            reply_stages(&receipts(case, 1).await),
            Vec::<&str>::new(),
            "{case}"
        );
    }
    assert_eq!(reply_stages(&receipts("all", 1).await), ["reply_accepted"]);
}

#[tokio::test]
async fn every_chunk_must_have_a_valid_bot_api_acknowledgement() {
    for case in ["missing", "malformed", "zero", "no-envelope"] {
        assert_eq!(
            reply_stages(&receipts(case, 1).await),
            ["reply_unconfirmed"],
            "{case}"
        );
    }
    assert_eq!(
        reply_stages(&receipts("lost", 1).await),
        ["reply_send_failed"]
    );
}

#[tokio::test]
async fn polling_connectors_do_not_share_update_receipt_keys() {
    let records = receipts("two-pollers", 2).await;
    let received: Vec<_> = records
        .iter()
        .filter(|record| record["stage"] == "update_received")
        .collect();
    assert_eq!(received.len(), 2);
    let mut scopes = BTreeMap::new();
    for record in received {
        let scope = record["connector_id"]
            .as_str()
            .expect("receipt has no connector scope");
        assert_eq!(uuid::Uuid::parse_str(scope).unwrap().get_version_num(), 4);
        assert!(
            scopes.insert(scope, Vec::new()).is_none(),
            "different pollers share a scope"
        );
    }
    for record in &records {
        let mut keys: Vec<_> = record
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["component", "connector_id", "stage", "update_id"]);
        assert_eq!(record["update_id"], UPDATE);
        scopes
            .get_mut(record["connector_id"].as_str().unwrap())
            .unwrap()
            .push(record["stage"].as_str().unwrap());
    }
    let mut chains: Vec<_> = scopes.into_values().collect();
    chains.sort_unstable();
    assert_eq!(
        chains,
        [
            vec!["update_received", "handler_started", "handler_returned"],
            vec![
                "update_received",
                "handler_started",
                "reply_accepted",
                "handler_returned"
            ]
        ]
    );
}
