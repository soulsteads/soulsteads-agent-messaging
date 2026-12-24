//! Telegram transport behind the existing HTTP connector API.
//!
//! `connectors::http::Platform` remains the public connector surface; these
//! modules hold its Telegram-specific mapping, media, outbound, and polling behavior.

pub(crate) mod inbound;
pub(crate) mod outbound;
pub(crate) mod skill_reviews;

use crate::{
    connectors::http::{Platform, PlatformSink},
    runtime::{Bridge, Sink},
};
use anyhow::{Result, bail};
use serde_json::json;

mod commands;
pub(super) mod model_menu;

#[derive(Clone, Copy)]
struct ReceiptScope {
    connector_id: uuid::Uuid,
    update_id: i64,
}

// Only the polled update's handler inherits the receipt correlation key.
tokio::task_local! {
    static RECEIPT_SCOPE: Option<ReceiptScope>;
}

fn observe(scope: Option<ReceiptScope>, stage: &'static str) {
    if let Some(scope) = scope {
        eprintln!(
            "{}",
            json!({
                "component":"telegram_delivery",
                "connector_id":scope.connector_id,
                "update_id":scope.update_id,
                "stage":stage,
            })
        );
    }
}

fn observe_reply(stage: &'static str) {
    if let Ok(scope) = RECEIPT_SCOPE.try_with(|scope| *scope) {
        observe(scope, stage);
    }
}
use std::sync::Arc;
use tokio::sync::{Semaphore, watch};

pub(crate) async fn poll(
    platform: Platform,
    bridge: Arc<Bridge>,
    shutdown: &mut watch::Receiver<bool>,
    capacity: &Arc<Semaphore>,
    tasks: &mut tokio::task::JoinSet<()>,
) -> Result<()> {
    let reviews = skill_reviews::settings(&bridge.config)?
        .map(skill_reviews::SkillReviews::new)
        .transpose()?
        .map(Arc::new);
    let notices = reviews.clone();
    let notice_shutdown = shutdown.clone();
    let notice_platform = platform.clone();
    let notice_bridge = bridge.clone();
    tokio::select! {
        result = poll_updates(platform, bridge, shutdown, capacity, tasks, reviews) => result,
        _ = async {
            match notices {
                Some(reviews) => reviews.notices(&notice_platform, &notice_bridge, notice_shutdown).await,
                None => std::future::pending::<()>().await,
            }
        } => Ok(()),
    }
}

async fn poll_updates(
    platform: Platform,
    bridge: Arc<Bridge>,
    shutdown: &mut watch::Receiver<bool>,
    capacity: &Arc<Semaphore>,
    tasks: &mut tokio::task::JoinSet<()>,
    reviews: Option<Arc<skill_reviews::SkillReviews>>,
) -> Result<()> {
    // Keep one bounded lane for approvals so 64 permission-waiting
    // prompts cannot prevent their own approval or denial.
    let controls = Arc::new(Semaphore::new(1));
    // Separate from handler capacity; dropping this set stops sync on shutdown.
    let mut menu_worker = tokio::task::JoinSet::new();
    let menu_queue = (bridge.config["telegram"]["nativeCommands"] == true).then(|| {
        let (tx, rx) = tokio::sync::mpsc::channel(32);
        menu_worker.spawn(commands::sync_menus(platform.clone(), rx));
        tx
    });
    let has_choices = menu_queue.is_some() && !reviews.as_ref().is_some_and(|reviews| reviews.reviews_only);
    let updates = if has_choices { json!(["message", "callback_query"]) } else { json!(["message"]) };
    let model_controls = Arc::new(Semaphore::new(8));
    let mut model_tasks = tokio::task::JoinSet::new();
    let drop_pending = bridge
        .env
        .get("TELEGRAM_DROP_PENDING")
        .is_some_and(|value| value == "1");
    let _ = tokio::select! {
        _=shutdown.changed()=>return Ok(()),
        result=platform.api("POST","deleteWebhook",json!({"drop_pending_updates":drop_pending}))=>result,
    };
    let mut offset = 0;
    if drop_pending {
        let pending = tokio::select! {
            _=shutdown.changed()=>return Ok(()),
            pending=platform.api("POST","getUpdates",json!({"timeout":0,"allowed_updates":updates}))=>pending,
        };
        if let Ok(pending) = pending {
            offset = pending
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|update| update["update_id"].as_i64())
                .max()
                .map(|id| id.saturating_add(1))
                .unwrap_or(0);
        }
    }
    let mut failures = 0u32;
    // One random scope per poller lifetime; never derive it from bot credentials or IDs.
    let connector_id = uuid::Uuid::new_v4();
    'telegram: loop {
        while model_tasks.try_join_next().is_some() {}
        if *shutdown.borrow() {
            break;
        }
        let updates = tokio::select! { _=shutdown.changed()=>break, updates=platform.api("POST","getUpdates",json!({"offset":offset,"timeout":30,"allowed_updates":updates}))=>updates };
        match updates {
            Ok(updates) => {
                failures = 0;
                for update in updates.as_array().into_iter().flatten() {
                    let update_id = update["update_id"].as_i64();
                    let scope = update_id.map(|update_id| ReceiptScope {
                        connector_id,
                        update_id,
                    });
                    observe(scope, "update_received");
                    if let Some(reviews) = &reviews
                        && let Some(event) = inbound::map(&platform, update)
                        && skill_reviews::is_control(&event)
                    {
                        if let Some(id) = update["update_id"].as_i64() {
                            offset = offset.max(id.saturating_add(1));
                        }
                        if !reviews.permits(&bridge, &event) {
                            continue;
                        }
                        let reviews = reviews.clone();
                        let platform = platform.clone();
                        let bridge = bridge.clone();
                        let permit = tokio::select! {
                            _ = shutdown.changed() => break 'telegram,
                            permit = controls.clone().acquire_owned() => permit.expect("Telegram control semaphore remains open"),
                        };
                        tasks.spawn(async move {
                            let _permit = permit;
                            reviews.handle(&platform, &bridge, event).await;
                        });
                        continue;
                    }
                    if reviews.as_ref().is_some_and(|reviews| reviews.reviews_only) {
                        if let Some(id) = update["update_id"].as_i64() {
                            offset = offset.max(id.saturating_add(1));
                        }
                        continue;
                    }
                    if let Some(query) = update.get("callback_query") {
                        if let Some(id) = update_id {
                            offset = offset.max(id.saturating_add(1));
                        }
                        if has_choices && let Ok(permit) = model_controls.clone().try_acquire_owned() {
                            let platform = platform.clone();
                            let bridge = bridge.clone();
                            let query = query.clone();
                            model_tasks.spawn(async move {
                                let _permit = permit;
                                model_menu::click(&platform, &bridge, &query).await;
                            });
                        }
                        continue;
                    }
                    let control = inbound::map(&platform, update)
                        .is_some_and(|event| crate::runtime::telegram_approval_control(&event));
                    let permit = if control {
                        tokio::select! {
                            _ = shutdown.changed() => break 'telegram,
                            permit = controls.clone().acquire_owned() => permit.expect("Telegram control semaphore remains open"),
                        }
                    } else {
                        match capacity.clone().try_acquire_owned() {
                            Ok(permit) => permit,
                            Err(tokio::sync::TryAcquireError::NoPermits) => {
                                // Recheck all normal transport/address gates before refusal,
                                // but never download media or start a native turn for work refused
                                // at this bounded ordinary-capacity boundary.
                                if let Some(event) =
                                    inbound::admit(&platform, &bridge, update).await?
                                {
                                    let sink = PlatformSink::new(platform.clone(), event);
                                    tokio::select! {
                                        _ = shutdown.changed() => break 'telegram,
                                        result = sink.emit(json!({
                                            "type":"notice",
                                            "text":"Busy: this message was not accepted or run. Please retry shortly."
                                        })) => result?,
                                    }
                                }
                                if let Some(id) = update["update_id"].as_i64() {
                                    offset = offset.max(id.saturating_add(1));
                                }
                                continue;
                            }
                            Err(tokio::sync::TryAcquireError::Closed) => {
                                bail!("Telegram polling semaphore closed")
                            }
                        }
                    };
                    if let Some(id) = update["update_id"].as_i64() {
                        offset = offset.max(id.saturating_add(1));
                    }
                    let platform = platform.clone();
                    let bridge = bridge.clone();
                    let update = update.clone();
                    let menu_queue = menu_queue.clone();
                    tasks.spawn(RECEIPT_SCOPE.scope(scope, async move {
                        let _permit = permit;
                        let event = match platform.prepare(&bridge, &update).await {
                            Ok(Some(event)) => event,
                            Ok(None) => {
                                observe(scope, "update_not_dispatched");
                                return;
                            }
                            Err(_) => {
                                observe(scope, "prepare_failed");
                                return;
                            }
                        };
                        if let Some(queue) = menu_queue
                            && let Some(target) =
                                commands::private_menu_target(&update, &event.room)
                        {
                            // Full queues and Telegram registration failures never block a turn.
                            let _ = queue.try_send(target);
                        }
                        observe(scope, "handler_started");
                        let sink = PlatformSink::new(platform, event.clone())
                            .with_thread_isolation(crate::config::boolean(
                                &bridge.config[&event.platform],
                                "threadIsolation",
                            ));
                        let result = bridge.handle(event, &sink).await;
                        observe(
                            scope,
                            if result.is_ok() {
                                "handler_returned"
                            } else {
                                "handler_failed"
                            },
                        );
                    }));
                }
            }
            Err(_) => {
                failures += 1;
                if failures >= 10 {
                    bail!("Telegram polling retry limit reached");
                }
                let delay = std::time::Duration::from_secs((1u64 << failures.min(5)).min(30));
                tokio::select! { _=shutdown.changed()=>break, _=tokio::time::sleep(delay)=>{} }
            }
        }
        while tasks.try_join_next().is_some() {}
    }
    Ok(())
}
