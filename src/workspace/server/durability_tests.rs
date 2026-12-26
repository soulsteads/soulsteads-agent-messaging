use super::*;
use std::sync::atomic::Ordering;

fn fixture() -> (tempfile::TempDir, Workspace) {
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let config = Config {
        directory: dir.path().canonicalize().unwrap(),
        owner: "fixture-owner".into(),
        origin: "https://workspace.example.org".into(),
        agents: vec![],
        setup_only: false,
        backend_choices: Default::default(),
        directory_choices: Default::default(),
        tool_approvals: false,
        browser_login: false,
        manager_login_origin: None,
        configuration_editor: None,
        connector_credential_setup: Default::default(),
        telegram_live_apply: false,
        telegram_credential_write: false,
        network: Default::default(),
        goal_status: None,
    };
    let workspace = Workspace::bind(config, BTreeMap::new()).unwrap();
    (dir, workspace)
}

#[test]
fn goal_status_only_turns_use_the_bounded_activity_cache() {
    let terminal = crate::goal_status::tests::verified();
    let status = crate::goal_status::Status::default();
    let active = crate::goal_status::Active {
        session: terminal["sessionId"].as_str().unwrap().into(),
        status: status.clone(),
    };
    active.accept(&terminal, true);
    let goal = status.latest().unwrap().after_turn();
    let mut workers = Workers::default();
    let conversation = Uuid::new_v4();
    let original = Uuid::new_v4();
    workers.remember_activity(CachedActivity {
        conversation,
        turn: original,
        log: ActivityLog::default(),
        home_failure: None,
        goal: Some(goal.clone()),
        recovery: None,
        goal_absent: false,
    });
    assert_eq!(
        workers.recent_activity.front().unwrap().goal.as_ref(),
        Some(&goal)
    );
    assert!(workers.activity_turn_ids(conversation).is_empty());

    for _ in 0..MAX_RECENT_ACTIVITY {
        workers.remember_activity(CachedActivity {
            conversation: Uuid::new_v4(),
            turn: Uuid::new_v4(),
            log: ActivityLog::default(),
            home_failure: None,
            goal: Some(goal.clone()),
            recovery: None,
            goal_absent: false,
        });
    }
    assert_eq!(workers.recent_activity.len(), MAX_RECENT_ACTIVITY);
    assert!(
        workers
            .recent_activity
            .iter()
            .all(|entry| entry.turn != original)
    );
}

#[test]
fn workspace_image_budget_reserves_frame_and_http_headroom() {
    use crate::backend::Transport;
    let acp = image_budget(Transport::Acp);
    let native = image_budget(Transport::OpenCodeNative);
    assert_eq!(acp.max_file, acp.max_total);
    assert_eq!(
        native.max_file,
        crate::native_client::IMAGE_BASE64_MAX_BYTES / 4 * 3
    );
    assert!(native.max_total > acp.max_total);
    for (budget, wire) in [
        (acp, crate::acp::STDIO_FRAME_MAX_BYTES),
        (native, MAX_TURN_BODY),
    ] {
        assert!((budget.max_total + MAX_IMAGES * 2).div_ceil(3) * 4 + IMAGE_WIRE_HEADROOM <= wire);
    }
}

#[tokio::test]
async fn shutdown_reports_a_replaced_socket_path_without_removing_it() {
    let (dir, workspace) = fixture();
    let path = dir.path().join("workspace.sock");
    fs::remove_file(&path).unwrap();
    fs::write(&path, "replacement").unwrap();
    let (_shutdown, stop) = watch::channel(true);
    let result = workspace.serve(stop).await;
    assert_eq!(fs::read_to_string(path).unwrap(), "replacement");
    assert!(
        result.is_err(),
        "reported clean shutdown despite a replaced socket path"
    );
}

#[tokio::test]
async fn settings_retry_observes_only_committed_revision() {
    let (_dir, workspace) = fixture();
    let core = workspace.core;
    let app = App {
        core: core.clone(),
        workers: Arc::default(),
        stop: watch::channel(false).1,
    };
    let setting = |revision| {
        Json(Settings {
            revision,
            default_agent: None,
            show_live_progress: false,
        })
    };
    core.write_fault.store(1, Ordering::SeqCst);
    assert_eq!(
        save_settings(State(app.clone()), setting(1)).await.err(),
        Some(STORAGE)
    );
    assert_eq!(settings(State(app.clone())).await.unwrap().0.revision, 1);
    core.write_fault.store(2, Ordering::SeqCst);
    assert_eq!(
        save_settings(State(app.clone()), setting(1)).await.err(),
        Some(STORAGE)
    );
    assert_eq!(
        save_settings(State(app.clone()), setting(1)).await.err(),
        Some(CONFLICT)
    );
    let Json(saved) = save_settings(State(app), setting(2)).await.unwrap();
    assert_eq!(saved.revision, 2);
    assert!(!saved.show_live_progress);
}

#[tokio::test]
async fn settings_admitted_before_stop_cannot_write_after_final_settlement() {
    let (dir, workspace) = fixture();
    let core = workspace.core.clone();
    let before = fs::read(dir.path().join(JOURNAL)).unwrap();
    let (shutdown, stop) = watch::channel(false);
    let admitted = App {
        core: core.clone(),
        workers: Arc::default(),
        stop: stop.clone(),
    };
    let settings = Json(Settings {
        revision: 1,
        default_agent: None,
        show_live_progress: false,
    });
    // Model a handler that already crossed HTTP admission, but whose
    // decoded body only reaches the transaction after shutdown settles.
    let server = tokio::spawn(workspace.serve(stop));
    shutdown.send(true).unwrap();
    server.await.unwrap().unwrap();
    let result = save_settings(State(admitted), settings).await;
    assert_eq!(
        fs::read(dir.path().join(JOURNAL)).unwrap(),
        before,
        "a settings transaction wrote after shutdown settlement"
    );
    assert_eq!(
        result.err().map(|(status, _)| status),
        Some(StatusCode::SERVICE_UNAVAILABLE)
    );
}

#[tokio::test]
async fn terminal_result_survives_a_transient_journal_write_failure() {
    let (_dir, workspace) = fixture();
    let core = workspace.core;
    let conversation = Uuid::new_v4();
    let turn = Uuid::new_v4();
    let sink = Arc::new(TurnSink {
        progress: Mutex::default(),
        cancel: watch::channel(false).0,
        approvals: Mutex::default(),
        goal: None,
        recovery_opted_in: false,
    });
    let worker = core.register(turn, sink);
    core.journal_with(move |doc, tx| {
        doc.conversations.push(Conversation {
            id: conversation,
            agent: "fixture".into(),
            title: "Notes".into(),
            archived: false,
            revision: 2,
            creation: None,
            home_link: None,
            backend: None,
        });
        tx.insert(&Turn {
            id: turn,
            conversation,
            state: TurnState::Running,
            text: "Fixture".into(),
            attachments: 0,
            reply: String::new(),
            reply_truncated: false,
        })
        .unwrap();
        Ok(((), true))
    })
    .await
    .unwrap();
    worker.record(TerminalResult {
        state: TurnState::Completed,
        reply: "Actual reply".into(),
        reply_truncated: false,
    });
    drop(worker);
    core.write_fault.store(1, Ordering::SeqCst);
    assert_eq!(core.journal(|_| Ok(((), false))).await, Err(STORAGE));
    let settled = core
        .journal_with(move |_, tx| Ok((tx.get(turn).unwrap().unwrap(), false)))
        .await
        .unwrap();
    assert!(
        settled.state == TurnState::Completed,
        "known backend completion was lost after a journal fault"
    );
    assert_eq!(settled.reply, "Actual reply");
}

#[tokio::test]
async fn admission_with_lost_commit_ack_does_not_duplicate_turn_or_conversation() {
    let (_dir, workspace) = fixture();
    let core = workspace.core;
    let input = || NewTurn {
        revision: 0,
        text: "Notes".into(),
        images: Value::Null,
    };
    let first = Uuid::new_v4();
    let attempt = |turn| {
        reserve(
            &core,
            "fixture".into(),
            Value::Null,
            |_, _, _| image_budget(crate::backend::Transport::Acp),
            turn,
            input(),
            |_, _, _| Ok(()),
        )
    };
    core.write_fault.store(2, Ordering::SeqCst);
    assert_eq!(attempt(first).await.err(), Some(STORAGE));
    assert_eq!(attempt(Uuid::new_v4()).await.err(), Some(CONFLICT));
    core.journal_with(move |doc, tx| {
        assert_eq!(doc.conversations.len(), 1);
        let page = tx.page(doc.conversations[0].id, None).unwrap().unwrap();
        assert_eq!(page.turns.len(), 1);
        assert_eq!(page.turns[0].id, first);
        assert!(page.turns[0].state == TurnState::Interrupted);
        Ok(((), false))
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn workspace_native_binding_publication_checks_the_owning_turn_and_commit() {
    for fault in [1, 2] {
        let (_dir, workspace) = fixture();
        let core = workspace.core;
        let id = Uuid::new_v4();
        let turn = Uuid::new_v4();
        let sink = Arc::new(TurnSink {
            progress: Mutex::default(),
            cancel: watch::channel(false).0,
            approvals: Mutex::default(),
            goal: None,
            recovery_opted_in: false,
        });
        let _worker = core.register(turn, sink);
        let selection = WorkspaceHomeLink {
            approval: Some(format!("home-codex-sha256:{}", "a".repeat(64))),
            state: HomeState::Active,
            binding: HomeBinding::Pending,
        };
        let initial = selection.clone();
        core.journal_with(move |doc, tx| {
            doc.conversations.push(Conversation {
                id,
                agent: "fixture".into(),
                title: "Fixture".into(),
                archived: false,
                revision: 2,
                creation: None,
                home_link: Some(initial),
                backend: None,
            });
            tx.insert(&Turn {
                id: turn,
                conversation: id,
                state: TurnState::Running,
                text: "Fixture pending".into(),
                attachments: 0,
                reply: String::new(),
                reply_truncated: false,
            })
            .map_err(storage)?;
            Ok(((), true))
        })
        .await
        .unwrap();
        let binding = HomeBinding::Native {
            thread: Uuid::new_v4(),
            workspace: PathBuf::from("/fixture/project"),
        };
        assert_eq!(
            core.publish_home_binding(id, Uuid::new_v4(), selection.clone(), binding.clone())
                .await,
            Err(CONFLICT)
        );
        core.write_fault.store(fault, Ordering::SeqCst);
        assert_eq!(
            core.publish_home_binding(id, turn, selection.clone(), binding.clone())
                .await,
            Err(STORAGE)
        );
        let current = core
            .journal(|doc| {
                assert_eq!(doc.conversations[0].revision, 2);
                Ok((doc.conversations[0].home_link.clone().unwrap(), false))
            })
            .await
            .unwrap();
        assert_eq!(current.approval, selection.approval);
        assert_eq!(current.state, selection.state);
        assert_eq!(
            current.binding,
            if fault == 1 {
                HomeBinding::Pending
            } else {
                binding
            }
        );
    }
}

#[tokio::test]
async fn journal_recovers_abandoned_turns_after_write_failures() {
    for fault in [1, 2] {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let config = Config {
            directory: dir.path().canonicalize().unwrap(),
            owner: "fixture-owner".into(),
            origin: "https://workspace.example.org".into(),
            agents: vec![],
            setup_only: false,
            backend_choices: Default::default(),
            directory_choices: Default::default(),
            tool_approvals: false,
            browser_login: false,
            manager_login_origin: None,
            configuration_editor: None,
            connector_credential_setup: Default::default(),
            telegram_live_apply: false,
            telegram_credential_write: false,
            network: Default::default(),
            goal_status: None,
        };
        let workspace = Workspace::bind(config, BTreeMap::new()).unwrap();
        let core = workspace.core;
        let conversation = Uuid::new_v4();
        let turn = Uuid::new_v4();
        let (cancel, _receive) = watch::channel(false);
        let sink = Arc::new(TurnSink {
            progress: Mutex::default(),
            cancel,
            approvals: Mutex::default(),
            goal: None,
            recovery_opted_in: false,
        });
        let worker = core.register(turn, sink);
        if fault == 2 {
            core.write_fault.store(fault, Ordering::SeqCst);
        }
        let admitted = core
            .journal_with(move |doc, tx| {
                doc.conversations.push(Conversation {
                    id: conversation,
                    agent: "fixture".into(),
                    title: "Notes".into(),
                    archived: false,
                    revision: 2,
                    creation: None,
                    home_link: None,
                    backend: None,
                });
                tx.insert(&Turn {
                    id: turn,
                    conversation,
                    state: TurnState::Running,
                    text: "Fixture".into(),
                    attachments: 0,
                    reply: String::new(),
                    reply_truncated: false,
                })
                .unwrap();
                Ok(((), true))
            })
            .await;
        if fault == 1 {
            admitted.unwrap();
            core.write_fault.store(fault, Ordering::SeqCst);
            assert!(
                core.journal_with(move |_, tx| {
                    let mut row = tx.get(turn).unwrap().unwrap();
                    row.state = TurnState::Completed;
                    tx.finish(&row).unwrap();
                    Ok(((), true))
                })
                .await
                .is_err()
            );
        } else {
            assert!(admitted.is_err());
        }
        // A browser read may still own a progress handle after its worker exits.
        let browser_read = core.progress(turn).unwrap();
        drop(worker);
        assert!(
            core.journal_with(move |_, tx| Ok((
                tx.get(turn).unwrap().unwrap().state == TurnState::Interrupted,
                false
            )))
            .await
            .unwrap(),
            "abandoned turn still running after write fault {fault}"
        );
        drop(browser_read);
        let disk = core.disk.lock().await;
        let tx = disk.begin().unwrap();
        assert!(tx.get(turn).unwrap().unwrap().state == TurnState::Interrupted);
    }
}
