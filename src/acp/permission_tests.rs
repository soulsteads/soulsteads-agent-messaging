use super::*;
async fn client(root: &std::path::Path, mode: &str, timeout: Duration) -> Client {
    client_with_params(root, mode, timeout, json!({})).await
}
async fn client_with_params(
    root: &std::path::Path,
    mode: &str,
    timeout: Duration,
    params: Value,
) -> Client {
    Client::connect(Options {
        command: "python3".into(),
        args: vec![
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/matrix-approval-peer.py"
            )
            .into(),
        ],
        cwd: root.into(),
        env: BTreeMap::from([
            (
                "APPROVAL_AUDIT".into(),
                root.join("rpc.jsonl").to_str().unwrap().into(),
            ),
            ("APPROVAL_MODE".into(), mode.into()),
            ("APPROVAL_REQUEST".into(), params.to_string()),
        ]),
        inherit_env: false,
        timeout,
    })
    .await
    .unwrap()
}
fn replies(root: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(root.join("rpc.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|value| value["id"] == 900 && value.get("method").is_none())
        .collect()
}
async fn wait_reply(root: &std::path::Path) -> Vec<Value> {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let values = replies(root);
            if !values.is_empty() {
                break values;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn dispatched_permission_wait_does_not_consume_prompt_deadline() {
    let root = tempfile::tempdir().unwrap();
    let client = client(root.path(), "", Duration::from_millis(250)).await;
    client.new_session().await.unwrap();
    let (mut requests, _guard) = client.permission_handler();
    let task = {
        let client = client.clone();
        tokio::spawn(async move { client.prompt("work", vec![]).await })
    };
    let request = tokio::time::timeout(Duration::from_secs(2), requests.recv())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let alive = request.current.load(Ordering::SeqCst) && !task.is_finished();
    let _ = request
        .reply
        .send(json!({"outcome":"selected", "optionId":"native-once"}));
    let result = task.await.unwrap();
    client.shutdown().await.unwrap();
    assert!(
        alive,
        "valid approval wait consumed the ordinary prompt deadline"
    );
    result.unwrap();
    assert_eq!(
        replies(root.path())[0]["result"]["outcome"]["optionId"],
        "native-once"
    );
}
#[tokio::test]
async fn pending_followup_approval_keeps_original_collector_alive() {
    let root = tempfile::tempdir().unwrap();
    let client = client(root.path(), "followup", Duration::from_millis(250)).await;
    client.new_session().await.unwrap();
    let (mut requests, _guard) = client.permission_handler();
    let mut events = client.subscribe();
    let task = {
        let client = client.clone();
        tokio::spawn(async move { client.prompt("work", vec![]).await })
    };
    tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    let forward = {
        let client = client.clone();
        tokio::spawn(async move { client.forward("followup").await })
    };
    let request = tokio::time::timeout(Duration::from_secs(2), requests.recv())
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let alive =
        request.current.load(Ordering::SeqCst) && !task.is_finished() && !forward.is_finished();
    let _ = request
        .reply
        .send(json!({"outcome":"selected", "optionId":"native-once"}));
    let result = task.await.unwrap();
    let forwarded = forward.await.unwrap();
    client.shutdown().await.unwrap();
    assert!(
        alive,
        "original collector timed out during pending followup approval"
    );
    result.unwrap();
    forwarded.unwrap();
    assert_eq!(
        replies(root.path())[0]["result"]["outcome"]["optionId"],
        "native-once"
    );
}
#[tokio::test(start_paused = true)]
async fn approval_clock_credits_union_without_resetting_the_hard_cap() {
    let mut permissions = Permissions::default();
    let clock = permissions.clock.subscribe();
    let deadline = RequestDeadline::new(Duration::from_secs(300), Some(clock));
    permissions.begin_wait("a");
    tokio::time::advance(Duration::from_secs(200)).await;
    permissions.begin_wait("b");
    tokio::time::advance(Duration::from_secs(100)).await;
    permissions.end_wait("a");
    tokio::time::advance(Duration::from_secs(200)).await;
    permissions.end_wait("b");
    assert_eq!(
        permissions.clock.borrow().elapsed,
        Duration::from_secs(200 + 100 + 200)
    );
    assert!(permissions.clock.borrow().since.is_none());
    permissions.begin_wait("c");
    tokio::time::advance(APPROVAL_WAIT_CAP + Duration::from_secs(300)).await;
    assert!(deadline.wait(std::future::pending::<()>()).await.is_none());
    permissions.clear();
    assert!(permissions.waiting.is_empty());
    assert!(permissions.clock.borrow().since.is_none());
}
#[tokio::test]
async fn silent_prompt_waits_for_transport_failure_not_control_timeout() {
    let root = tempfile::tempdir().unwrap();
    let client = client(root.path(), "quiet", Duration::from_millis(250)).await;
    client.new_session().await.unwrap();
    let (_requests, _guard) = client.permission_handler();
    let worker = client.clone();
    let task = tokio::spawn(async move { worker.prompt("work", vec![]).await });
    tokio::time::sleep(Duration::from_millis(600)).await;
    let alive = !task.is_finished() && client.accepts_followups();
    client.shutdown().await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert!(alive, "silent prompt expired at control deadline");
    assert!(result.is_err(), "shutdown must settle the pending prompt");
}
#[tokio::test]
async fn approval_wait_does_not_extend_unrelated_control_rpc() {
    let root = tempfile::tempdir().unwrap();
    let client = client(root.path(), "", Duration::from_millis(250)).await;
    client.new_session().await.unwrap();
    let (mut requests, _guard) = client.permission_handler();
    let task = {
        let client = client.clone();
        tokio::spawn(async move { client.prompt("work", vec![]).await })
    };
    let request = requests.recv().await.unwrap();
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        client.request("fixture/hang", json!({})),
    )
    .await
    .unwrap();
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("ACP request timed out")
    );
    assert!(request.current.load(Ordering::SeqCst) && !task.is_finished());
    request
        .reply
        .send(json!({"outcome":"selected", "optionId":"native-once"}))
        .unwrap();
    task.await.unwrap().unwrap();
    client.shutdown().await.unwrap();
}
#[tokio::test]
async fn approval_decision_keeps_prompt_alive_until_transport_failure_without_replay() {
    let root = tempfile::tempdir().unwrap();
    let client = client(
        root.path(),
        "hold_after_decision",
        Duration::from_millis(250),
    )
    .await;
    client.new_session().await.unwrap();
    let (mut requests, _guard) = client.permission_handler();
    let task = {
        let client = client.clone();
        tokio::spawn(async move { client.prompt("work", vec![]).await })
    };
    let request = requests.recv().await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!task.is_finished());
    request
        .reply
        .send(json!({"outcome":"selected", "optionId":"native-once"}))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let alive = !task.is_finished() && client.accepts_followups();
    client.shutdown().await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert!(alive, "approval decision reintroduced a prompt deadline");
    assert!(result.is_err(), "shutdown must settle the pending prompt");
    assert_eq!(replies(root.path()).len(), 1);
    let audit = std::fs::read_to_string(root.path().join("rpc.jsonl")).unwrap();
    assert_eq!(
        audit
            .lines()
            .filter(
                |line| serde_json::from_str::<Value>(line).unwrap()["method"]
                    == "session/prompt"
            )
            .count(),
        1
    );
}
#[tokio::test]
async fn permission_stdout_reader_remains_live_and_fabricated_always_outcomes_cancel() {
    for outcome in [
        json!({"outcome":"selected", "optionId":"fabricated"}),
        json!({"outcome":"selected", "optionId":"native-always"}),
        json!({"outcome":"selected", "optionId":"native-once"}),
    ] {
        let root = tempfile::tempdir().unwrap();
        let client = client_with_params(root.path(), "", Duration::from_secs(3), json!({"options":[{"kind":"allow_once","optionId":"native-once"},{"kind":"allow_always","optionId":"native-always"}]})).await;
        client.new_session().await.unwrap();
        let (mut requests, _guard) = client.permission_handler();
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.prompt("work", vec![]).await })
        };
        let request = tokio::time::timeout(Duration::from_secs(2), requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(request.current.load(Ordering::SeqCst));
        assert!(
            tokio::time::timeout(Duration::from_secs(1), client.list_sessions())
                .await
                .unwrap()
                .unwrap()
                .is_empty()
        );
        assert!(
            replies(root.path()).is_empty(),
            "no early permission response"
        );
        let expected = if outcome["optionId"] == "native-once" {
            outcome.clone()
        } else {
            json!({"outcome":"cancelled"})
        };
        request.reply.send(outcome).unwrap();
        task.await.unwrap().unwrap();
        assert_eq!(
            wait_reply(root.path()).await[0]["result"]["outcome"],
            expected
        );
        client.shutdown().await.unwrap();
    }
}
#[tokio::test]
async fn permission_malformed_native_options_never_reach_the_handler() {
    for options in [
        json!([{"kind":"allow_once","optionId":"same"},{"kind":"reject_once","optionId":"same"}]),
        json!([{"kind":"allow_once","optionId":"once"},{"kind":"reject_once","optionId":12}]),
        json!([{"kind":"allow_always","optionId":"always"}]),
    ] {
        let root = tempfile::tempdir().unwrap();
        let client = client_with_params(
            root.path(),
            "",
            Duration::from_secs(3),
            json!({"options":options}),
        )
        .await;
        client.new_session().await.unwrap();
        let (mut requests, _guard) = client.permission_handler();
        let mut task = {
            let client = client.clone();
            tokio::spawn(async move { client.prompt("work", vec![]).await })
        };
        let received =
            tokio::select! { request = requests.recv() => request, _ = &mut task => None };
        let dispatched = received.is_some();
        if let Some(request) = received {
            let _ = request.reply.send(json!({"outcome":"cancelled"}));
            let _ = task.await;
        }
        client.shutdown().await.unwrap();
        assert!(
            !dispatched,
            "malformed or missing allow_once options reached handler: {options}"
        );
        assert_eq!(
            replies(root.path())[0]["result"]["outcome"],
            json!({"outcome":"cancelled"})
        );
    }
}
#[tokio::test]
async fn permission_lifecycle_invalidates_current_operation_once() {
    for action in [
        "cancel",
        "new",
        "load",
        "close",
        "delete",
        "replace",
        "shutdown",
        "abort",
        "handler-drop",
    ] {
        let root = tempfile::tempdir().unwrap();
        let timeout = if action == "handler-drop" {
            Duration::from_millis(150)
        } else {
            Duration::from_secs(3)
        };
        let client = client(root.path(), "", timeout).await;
        client.new_session().await.unwrap();
        let (mut requests, _guard) = client.permission_handler();
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.prompt("work", vec![]).await })
        };
        let request = tokio::time::timeout(Duration::from_secs(2), requests.recv())
            .await
            .unwrap()
            .unwrap();
        match action {
            "cancel" => client.cancel().await.unwrap(),
            "new" => {
                client.new_session().await.unwrap();
            }
            "load" => {
                assert!(
                    client
                        .load_session("approval-session", false)
                        .await
                        .is_err()
                );
            }
            "close" => client.close_session().await.unwrap(),
            "delete" => client.delete_session().await.unwrap(),
            "replace" => {
                let (_requests, _new_guard) = client.permission_handler();
            }
            "shutdown" => client.shutdown().await.unwrap(),
            "abort" => {
                task.abort();
                tokio::task::yield_now().await;
            }
            "handler-drop" => drop(_guard),
            _ => unreachable!(),
        }
        assert!(
            !request.current.load(Ordering::SeqCst),
            "current after {action}"
        );
        let _ = request
            .reply
            .send(json!({"outcome":"selected", "optionId":"native-once"}));
        let _ = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap();
        if action != "shutdown" {
            let values = wait_reply(root.path()).await;
            assert_eq!(values.len(), 1, "replies after {action}");
            assert_eq!(
                values[0]["result"]["outcome"],
                json!({"outcome":"cancelled"}),
                "outcome after {action}"
            );
        }
        client.shutdown().await.unwrap();
    }
}
#[tokio::test]
async fn permission_duplicate_completion_and_process_loss_invalidate_without_replay() {
    for mode in ["duplicate", "complete", "exit"] {
        let root = tempfile::tempdir().unwrap();
        let client = client(root.path(), mode, Duration::from_secs(3)).await;
        client.new_session().await.unwrap();
        let (mut requests, _guard) = client.permission_handler();
        let task = {
            let client = client.clone();
            tokio::spawn(async move { client.prompt("work", vec![]).await })
        };
        let request = tokio::time::timeout(Duration::from_secs(2), requests.recv())
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while request.current.load(Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let _ = request
            .reply
            .send(json!({"outcome":"selected", "optionId":"native-once"}));
        let _ = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap();
        if mode != "exit" {
            let values = wait_reply(root.path()).await;
            assert_eq!(values.len(), 1);
            assert_eq!(
                values[0]["result"]["outcome"],
                json!({"outcome":"cancelled"})
            );
        }
        client.shutdown().await.unwrap();
    }
}
#[tokio::test]
async fn permission_dropping_last_client_has_no_retained_task_cycle() {
    let root = tempfile::tempdir().unwrap();
    let client = client(root.path(), "", Duration::from_secs(3)).await;
    client.new_session().await.unwrap();
    let (mut requests, guard) = client.permission_handler();
    let task = {
        let client = client.clone();
        tokio::spawn(async move { client.prompt("work", vec![]).await })
    };
    let request = tokio::time::timeout(Duration::from_secs(2), requests.recv())
        .await
        .unwrap()
        .unwrap();
    let weak = Arc::downgrade(&client.inner);
    task.abort();
    let _ = task.await;
    drop(guard);
    drop(client);
    drop(request);
    drop(requests);
    tokio::time::timeout(Duration::from_secs(2), async {
        while weak.upgrade().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
#[tokio::test]
async fn permission_cancel_while_reply_write_is_blocked_cannot_deliver_a_stale_grant() {
    let root = tempfile::tempdir().unwrap();
    let client = client(root.path(), "", Duration::from_secs(3)).await;
    client.new_session().await.unwrap();
    let (mut requests, _guard) = client.permission_handler();
    let task = {
        let client = client.clone();
        tokio::spawn(async move { client.prompt("work", vec![]).await })
    };
    let request = tokio::time::timeout(Duration::from_secs(2), requests.recv())
        .await
        .unwrap()
        .unwrap();
    let stdin = client.inner.stdin.lock().await;
    let generation = client.inner.permissions.lock().unwrap().generation;
    request
        .reply
        .send(json!({"outcome":"selected", "optionId":"native-once"}))
        .unwrap();
    tokio::task::yield_now().await;
    let cancel = {
        let client = client.clone();
        tokio::spawn(async move { client.cancel().await })
    };
    tokio::time::timeout(Duration::from_secs(1), async {
        while client.inner.permissions.lock().unwrap().generation == generation {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(stdin);
    cancel.await.unwrap().unwrap();
    task.await.unwrap().unwrap();
    let actual = wait_reply(root.path()).await;
    client.shutdown().await.unwrap();
    assert_eq!(actual.len(), 1);
    assert_eq!(
        actual[0]["result"]["outcome"],
        json!({"outcome":"cancelled"}),
        "cancellation must revalidate a decision after waiting for stdin"
    );
}
#[tokio::test]
async fn abandoned_cancel_receipt_cannot_acknowledge_the_next_cancel() {
    for abort in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let client = client(root.path(), "", Duration::from_millis(150)).await;
        client.new_session().await.unwrap();
        let stdin = client.inner.stdin.lock().await;
        let first = {
            let client = client.clone();
            tokio::spawn(async move { client.cancel().await })
        };
        tokio::time::timeout(Duration::from_secs(1), async {
            while client.inner.cancel_writes.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        if abort {
            first.abort();
            let _ = first.await;
        } else {
            assert!(
                first
                    .await
                    .unwrap()
                    .unwrap_err()
                    .to_string()
                    .contains("timed out")
            );
        }
        let second = {
            let client = client.clone();
            tokio::spawn(async move { client.cancel().await })
        };
        tokio::time::timeout(Duration::from_secs(1), async {
            while client.inner.cancel_writes.lock().unwrap().len() != 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(!second.is_finished());
        drop(stdin);
        second.await.unwrap().unwrap();
        assert!(client.inner.cancel_writes.lock().unwrap().is_empty());
        client.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn permission_reply_write_timeout_invalidates_transport_without_replay() {
    let root = tempfile::tempdir().unwrap();
    let client = client(root.path(), "", Duration::from_millis(150)).await;
    client.new_session().await.unwrap();
    let (mut requests, _guard) = client.permission_handler();
    let task = {
        let client = client.clone();
        tokio::spawn(async move { client.prompt("work", vec![]).await })
    };
    let request = tokio::time::timeout(Duration::from_secs(2), requests.recv())
        .await
        .unwrap()
        .unwrap();
    let stdin = client.inner.stdin.lock().await;
    request
        .reply
        .send(json!({"outcome":"selected", "optionId":"native-once"}))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while !client.inner.closed.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(client.inner.permissions.lock().unwrap().pending.is_empty());
    assert!(client.inner.permissions.lock().unwrap().handler.is_none());
    drop(stdin);
    assert!(task.await.unwrap().is_err());
    assert!(client.prompt("no replay", vec![]).await.is_err());
    assert!(
        replies(root.path()).is_empty(),
        "no stale grant after failed write"
    );
    client.shutdown().await.unwrap();
}
