//! Owns the work behind an authorized Workspace submission. HTTP only maps
//! the admission receipt or rejection; dropping the request cannot unown a turn.
use super::{
    Core, Error, MAX_ACTIVE, NewTurn, TerminalResult, Turn, TurnSink, TurnState, Worker,
    append_bounded, reserve,
};
use crate::runtime::{Bridge, WorkspaceToolApprovals};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc, time::Instant};
use tokio::{
    sync::{Mutex, oneshot, watch},
    task::JoinSet,
};
use uuid::Uuid;

const MAX_RECENT_ACTIVITY: usize = 8;

pub(super) enum SubmitError {
    AgentNotFound,
    Busy,
    ReceiptUnavailable,
    Reservation(Error),
    Cooldown { retry_after_seconds: u64 },
}

#[derive(Clone)]
pub(super) struct TurnService {
    core: Arc<Core>,
    workers: Arc<Mutex<JoinSet<()>>>,
    // A Workspace has one owner; each configured agent has its own cooldown.
    // Serialize only admission for that agent, not the full prompt or other channels.
    last_accepted: Arc<BTreeMap<String, Arc<Mutex<Option<Instant>>>>>,
}

impl TurnService {
    pub(super) fn new(core: Arc<Core>) -> Self {
        Self {
            last_accepted: Arc::new(
                core.agents
                    .keys()
                    .map(|name| (name.clone(), Arc::default()))
                    .collect(),
            ),
            core,
            workers: Arc::default(),
        }
    }

    pub(super) async fn submit(
        &self,
        stop: &watch::Receiver<bool>,
        agent: String,
        input: NewTurn,
    ) -> Result<Turn, SubmitError> {
        let bridge = self
            .core
            .agents
            .get(&agent)
            .ok_or(SubmitError::AgentNotFound)?
            .clone();
        let cooldown = self
            .last_accepted
            .get(&agent)
            .ok_or(SubmitError::AgentNotFound)?
            .clone();
        let mut workers = self.workers.lock().await;
        while let Some(result) = workers.try_join_next() {
            if result.is_err() {
                eprintln!("Private workspace turn task failed");
            }
        }
        if *stop.borrow() || stop.has_changed().is_err() || workers.len() >= MAX_ACTIVE {
            return Err(SubmitError::Busy);
        }
        let core = self.core.clone();
        let (ack, receipt) = oneshot::channel();
        // Keep the transaction and the backend attempt owned even when the HTTP
        // caller times out. A successful receipt only says the turn was saved.
        workers.spawn(async move {
            let mut last = cooldown.lock().await;
            if let Some(retry_after_seconds) = remaining_cooldown(*last, &bridge.config) {
                let _ = ack.send(Err(SubmitError::Cooldown {
                    retry_after_seconds,
                }));
                return;
            }

            let turn_id = Uuid::new_v4();
            let (cancel, receiver) = watch::channel(false);
            let sink = Arc::new(TurnSink {
                progress: Mutex::default(),
                cancel,
                approvals: Mutex::default(),
            });
            let worker = core.register(turn_id, sink.clone());
            match reserve(
                &core,
                agent,
                bridge.config["web"]["attachments"].clone(),
                turn_id,
                input,
            )
            .await
            {
                Ok((turn, images)) => {
                    *last = Some(Instant::now());
                    drop(last);
                    let _ = ack.send(Ok(turn.clone()));
                    run_turn(worker, turn, bridge, images, &sink, receiver).await;
                }
                Err(error) => {
                    let _ = ack.send(Err(SubmitError::Reservation(error)));
                }
            }
        });
        drop(workers);
        receipt.await.map_err(|_| SubmitError::ReceiptUnavailable)?
    }

    pub(super) async fn shutdown(&self) {
        self.workers.lock().await.shutdown().await;
    }
}

fn remaining_cooldown(last: Option<Instant>, config: &Value) -> Option<u64> {
    // The bridge's previous limiter forgot entries after 600 seconds. Preserve
    // that effective window while keeping Workspace separate from legacy ingress.
    let seconds = crate::config::rate_limit_seconds(config).min(600.0);
    last.and_then(|last| {
        let remaining = seconds - last.elapsed().as_secs_f64();
        (remaining > 0.0).then(|| remaining.ceil() as u64)
    })
}

async fn run_turn(
    worker: Worker<'_>,
    turn: Turn,
    bridge: Arc<Bridge>,
    images: Vec<Value>,
    sink: &TurnSink,
    cancel: watch::Receiver<bool>,
) {
    let turns = worker.core.turns.clone();
    let id = worker.id;
    let collected = Arc::new(move |text: &str, stop: Option<&str>| {
        let state = match stop {
            Some("end_turn") => TurnState::Completed,
            Some("cancelled") => TurnState::Cancelled,
            _ => TurnState::Stopped,
        };
        let text = text.to_owned();
        let mut reply = String::new();
        let reply_truncated = append_bounded(&mut reply, &text);
        let mut turns = turns.lock().unwrap();
        // Only the owning worker can publish a terminal result.
        if turns.active.contains_key(&id) {
            turns.pending.entry(id).or_insert(TerminalResult {
                state,
                reply,
                reply_truncated,
            });
        }
    });
    let approval_sink = worker
        .core
        .config
        .tool_approvals
        .then_some(sink as &dyn WorkspaceToolApprovals);
    let result = bridge
        .workspace_prompt(
            &worker.core.config.owner,
            turn.conversation,
            turn.id,
            &turn.text,
            images,
            (sink, cancel, collected, approval_sink),
        )
        .await;
    sink.cancel_approvals().await;
    let activity = sink.progress.lock().await.activity.clone();
    if !activity.notices.is_empty() || !activity.output.is_empty() || activity.incomplete {
        let mut turns = worker.core.turns.lock().unwrap();
        if turns.recent_activity.len() >= MAX_RECENT_ACTIVITY {
            turns.recent_activity.pop_front();
        }
        turns.recent_activity.push_back((turn.id, activity));
    }
    if let Err(error) = result {
        worker.record(TerminalResult {
            state: if error.is::<crate::backend::PromptNotDispatched>() {
                TurnState::Cancelled
            } else {
                TurnState::Interrupted
            },
            reply: String::new(),
            reply_truncated: false,
        });
    }
    let core = worker.core;
    // Keep the durable turn running until this worker releases its transport
    // fence. Shutdown also releases it, but only after disabling admission.
    drop(worker);
    if core.journal(|_| Ok(((), false))).await.is_err() {
        eprintln!("Could not confirm private workspace turn completion");
    }
}
