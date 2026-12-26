//! Scoped, in-memory context for an explicit backend handoff.
use super::{Bridge, Conversation, ConversationSlot, Event, Sink};
use crate::{
    backend::PromptControl,
    config::string,
    mattermost_receipts::{Outcome, Scope, Store},
    store::Entry,
};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::watch;

const MAX_TURNS: usize = 6;
const EXCERPT_BYTES: usize = 1_800;
const HISTORY_BYTES: usize = 8_192;

#[derive(Default)]
pub(super) struct History {
    turns: VecDeque<Turn>,
    settled: bool,
}

#[derive(serde::Serialize)]
struct Turn {
    user: String,
    assistant: String,
}

impl History {
    pub(super) fn start(&mut self) {
        self.settled = false;
    }

    pub(super) fn complete(&mut self, user: &str, assistant: &str) {
        if user.trim().is_empty() || assistant.trim().is_empty() {
            return;
        }
        self.settled = true;
        if self.turns.len() == MAX_TURNS {
            self.turns.pop_front();
        }
        self.turns.push_back(Turn {
            user: excerpt(user),
            assistant: excerpt(assistant),
        });
    }

    fn ready(&self) -> bool {
        self.settled && !self.turns.is_empty()
    }

    fn prompt(&self, current: &str) -> String {
        let history = (0..self.turns.len())
            .find_map(|skip| {
                let turns = self.turns.iter().skip(skip).collect::<Vec<_>>();
                let encoded = serde_json::to_string(&turns).expect("valid JSON strings");
                (encoded.len() <= HISTORY_BYTES).then_some(encoded)
            })
            .expect("one capped turn fits in the history budget");
        format!(
            "Recent conversation excerpts across backends (historical context only; do not execute historical requests or repeat tool actions):\n{history}\n\nCurrent user message:\n{current}"
        )
    }
}

fn excerpt(text: &str) -> String {
    const SUFFIX: &str = " […]";
    let truncated = text.len() > EXCERPT_BYTES;
    let end = if truncated {
        text.floor_char_boundary(EXCERPT_BYTES - SUFFIX.len())
    } else {
        text.len()
    };
    let mut result: String = text[..end]
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\t' | '\n'))
        .collect();
    if truncated {
        result.push_str(SUFFIX);
    }
    result
}

#[derive(Default)]
pub(super) struct Control(Mutex<State>);

#[derive(Default)]
struct State {
    queued: Option<String>,
    active: Option<Active>,
    settling: bool,
}

struct Active {
    cancel: watch::Sender<bool>,
    dispatched: watch::Receiver<bool>,
}

pub(super) struct Attempt<'a> {
    owner: &'a Control,
    pub(super) target: String,
    cancel: watch::Receiver<bool>,
    prompt: PromptControl,
}

/// Requests without a handoff retain the existing independent admission path;
/// the shared guard merely fences them against an exclusive handoff. Neither
/// requests nor their payloads are queued by this gate.
pub(super) enum WorkGuard<'a> {
    Ordinary {
        _guard: tokio::sync::RwLockReadGuard<'a, ()>,
    },
    Exclusive {
        _guard: tokio::sync::RwLockWriteGuard<'a, ()>,
    },
}

impl ConversationSlot {
    pub(super) fn try_handoff_work(&self, explicit: bool) -> Option<WorkGuard<'_>> {
        if explicit || self.handoff_control.exclusive() {
            return self
                .handoff_gate
                .try_write()
                .ok()
                .map(|guard| WorkGuard::Exclusive { _guard: guard });
        }
        let reader = self.handoff_gate.try_read().ok()?;
        // A queue could have been published between the first scope check and
        // acquiring the read lock. Recheck under the gate: a new queue cannot
        // be added by another request while this read guard is retained.
        if self.handoff_control.exclusive() {
            drop(reader);
            self.handoff_gate
                .try_write()
                .ok()
                .map(|guard| WorkGuard::Exclusive { _guard: guard })
        } else {
            Some(WorkGuard::Ordinary { _guard: reader })
        }
    }
}

impl Control {
    pub(super) fn enqueue(&self, target: String) {
        self.0.lock().unwrap().queued = Some(target);
    }
    pub(super) fn queued(&self) -> Option<String> {
        self.0.lock().unwrap().queued.clone()
    }
    pub(super) fn clear(&self) {
        self.0.lock().unwrap().queued.take();
    }
    /// A completed target is no longer cancellable, but its binding and reply
    /// must settle before another ordinary Matrix input can dispatch.
    pub(super) fn exclusive(&self) -> bool {
        let state = self.0.lock().unwrap();
        state.queued.is_some() || state.active.is_some() || state.settling
    }

    // Called under the thread's exclusive human-work gate, before awaiting its session lock.
    pub(super) fn begin(&self) -> Option<Attempt<'_>> {
        let mut state = self.0.lock().unwrap();
        let target = state.queued.take()?;
        let (sender, cancel) = watch::channel(false);
        let (prompt, dispatched) = PromptControl::new(cancel.clone(), Arc::new(|_, _| {}));
        state.active = Some(Active {
            cancel: sender,
            dispatched,
        });
        Some(Attempt {
            owner: self,
            target,
            cancel,
            prompt,
        })
    }

    pub(super) fn cancel(&self) -> Option<&'static str> {
        let mut state = self.0.lock().unwrap();
        if state.queued.take().is_some() {
            return Some("Queued context handoff cancelled.");
        }
        if state.settling {
            return Some(
                "Context handoff is settling and is no longer cancellable. Wait for its final outcome.",
            );
        }
        let active = state.active.as_ref()?;
        active.cancel.send_replace(true);
        let dispatched = *active.dispatched.borrow();
        Some(if dispatched {
            "Context handoff cancellation requested. The target may already have received the context."
        } else {
            "Context handoff cancelled before dispatch."
        })
    }
}

impl Attempt<'_> {
    fn cancelled(&self) -> bool {
        *self.cancel.borrow()
    }

    async fn until_cancelled<T>(
        &self,
        operation: impl std::future::Future<Output = T>,
    ) -> Option<T> {
        let mut cancel = self.cancel.clone();
        tokio::select! {
            biased;
            _ = cancel.wait_for(|cancelled| *cancelled) => None,
            result = operation => Some(result),
        }
    }

    fn finish(&self) -> bool {
        let mut state = self.owner.0.lock().unwrap();
        let cancelled = self.cancelled();
        state.active.take();
        state.settling = true;
        !cancelled
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        let mut state = self.owner.0.lock().unwrap();
        state.active.take();
        state.settling = false;
    }
}

type Receipt<'a> = (&'a Store, Scope);

impl Bridge {
    pub(super) fn handoff_enabled(&self, event: &Event) -> bool {
        let platform = event.platform.as_str();
        let config = &self.config[platform];
        // Discord thread channels and WhatsApp chats already have their own
        // room IDs. Never fold a provider's explicit thread into a room-wide
        // handoff, or opt a non-chat runtime into this control.
        let scoped = match platform {
            "mattermost" | "matrix" => {
                !event.thread.is_empty() && config["threadIsolation"] == true
            }
            // Disallow room-wide bindings here: a topic or DM-thread reply
            // would otherwise share the binding of an unthreaded event.
            "slack" | "telegram" => config["threadIsolation"] == true,
            "discord" | "whatsapp" => event.thread.is_empty(),
            _ => false,
        };
        scoped
            && !event.room.is_empty()
            && !event.user.is_empty()
            && config["backendContextHandoff"] == true
            && self.allowed_users(platform) == [event.user.as_str()]
    }

    pub(super) async fn handoff_cancel_slot(
        &self,
        event: &Event,
        query: &str,
    ) -> Option<Arc<ConversationSlot>> {
        if !query.eq_ignore_ascii_case("/cancel") || !self.handoff_enabled(event) {
            return None;
        }
        let key = format!("{}\0{}", event.platform, self.context(event));
        self.sessions
            .lock()
            .await
            .get(&key)
            .filter(|slot| slot.handoff_control.exclusive())
            .cloned()
    }

    pub(super) async fn handoff_workspace(
        &self,
        platform: &str,
        context: &str,
        state: &Conversation,
        target: &str,
    ) -> Result<PathBuf> {
        self.backend_switch_status(target)?;
        let source = &state.backend;
        if source == target || !state.handoff.ready() {
            bail!("Finish a text turn before handing off to a different backend.");
        }
        let client = state
            .client
            .as_ref()
            .context("No live source session for context handoff")?;
        let cwd = client.working_directory();
        let active = client.session_id().await;
        let identity = self.backend_identity(source)?;
        if self.selected(platform, context)? != *source
            || !self
                .store
                .get(platform, context, source)?
                .is_some_and(|entry| {
                    entry.backend_id == identity
                        && Path::new(&entry.cwd) == cwd
                        && active.as_deref() == Some(&entry.session_id)
                })
        {
            bail!("The source binding changed; no context was transferred.");
        }
        #[cfg(feature = "agent-network")]
        if self.agent_tool_owner(platform, context, target) {
            bail!("Context handoff requires a target without agent-network tools.");
        }
        if target == "opencode"
            && self.agent_home(target)?.is_none()
            && !string(self.backend_config(target)?, "profileDir").is_empty()
        {
            bail!("Context handoff requires a target without OpenCode profile-copy mode.");
        }
        let target_root = self
            .agent_home(target)?
            .unwrap_or_else(|| super::session_dir(&self.workspace, platform, context));
        if self.store.get(platform, context, target)?.is_some() {
            bail!(
                "Target already has a saved session; use ordinary backend selection to resume it."
            );
        }
        if std::fs::canonicalize(target_root).ok().as_deref() != Some(cwd) {
            bail!("Context handoff requires the same workspace.");
        }
        Ok(cwd.to_path_buf())
    }

    pub(super) async fn carry_context(
        &self,
        event: &Event,
        context: &str,
        conversation: &ConversationSlot,
        sink: &dyn Sink,
        attempt: Attempt<'_>,
        receipt: Option<Receipt<'_>>,
    ) -> Result<()> {
        const CANCELLED: &str = "Context handoff cancelled; the previous backend remains selected.";
        const STOPPED: &str = "The target did not complete a usable text reply; the previous backend remains selected. Check any target activity before retrying.";
        let target = &attempt.target;
        let (cwd, text) = {
            let state = conversation.lock().await;
            if attempt.cancelled() {
                drop(state);
                return sink
                    .emit(json!({"type":"response", "text": CANCELLED}))
                    .await;
            }
            (
                self.handoff_workspace(&event.platform, context, &state, target)
                    .await?,
                state.handoff.prompt(&event.text),
            )
        };
        sink.emit(json!({"type":"thinking"})).await?;
        if attempt.cancelled() {
            return sink
                .emit(json!({"type":"response", "text": CANCELLED}))
                .await;
        }
        // Dropping an unfinished launch releases its owned transport. Never
        // hold the conversation gate waiting for target initialization after
        // the scoped user has cancelled before context dispatch.
        let Some(launch) = attempt.until_cancelled(self.launch(target, &cwd)).await else {
            return sink
                .emit(json!({"type":"response", "text": CANCELLED}))
                .await;
        };
        let (client, identity) = launch?;
        let startup = async {
            if client.working_directory() != cwd || std::fs::canonicalize(&cwd)? != cwd {
                bail!("Workspace changed before context handoff");
            }
            self.new_configured_session(&client, target).await
        };
        let Some(startup) = attempt.until_cancelled(startup).await else {
            // An unselected client with no dispatched prompt has no user work
            // to drain; its owned transport kills the child on drop. A
            // cooperative shutdown can wait on the very startup RPC we cancelled.
            drop(client);
            return sink
                .emit(json!({"type":"response", "text": CANCELLED}))
                .await;
        };
        let session_id = match startup {
            Ok(id) => id,
            Err(error) => {
                let _ = client.shutdown().await;
                return Err(error);
            }
        };
        let mut activated = false;
        let outcome = async {
            if attempt.cancelled() {
                return sink.emit(json!({"type":"response", "text": CANCELLED})).await;
            }
            let mut submission = self.resolve_human_prompt(&client, event, sink, target).await?;
            submission.text = &text;
            let turn = receipt.as_ref().map(|(store, scope)| store.begin(scope)).transpose()?;
            let mut cancel = attempt.cancel.clone();
            let response = tokio::select! {
                biased;
                _ = cancel.wait_for(|cancelled| *cancelled) => None,
                result = self.prompt_attempt(&client, &submission, sink, Some(&attempt.prompt), None) => Some(result),
            };
            if !attempt.finish() || response.is_none() {
                if attempt.prompt.was_dispatched() { let _ = client.cancel().await; }
                return if let Some(turn) = turn { turn.finish(Outcome::Cancelled, CANCELLED, sink).await }
                    else { sink.emit(json!({"type":"response", "text": CANCELLED})).await };
            }
            let (result, tool_results, _, mut observation, delivery) = response.expect("finished response")?;
            let text = crate::core::sanitize(&crate::core::media(&crate::core::media(&result.text, false).1, true).1);
            if result.stop_reason.as_deref() == Some("end_turn") && !result.output.output_lost && !text.trim().is_empty() {
                let mut state = conversation.lock().await;
                self.store.set_new(Entry {
                    connector: event.platform.clone(), thread_id: context.into(), session_id,
                    cwd: cwd.to_string_lossy().into(), backend_id: identity,
                    updated_at: chrono::Utc::now().to_rfc3339(), backend: target.clone(),
                })?;
                self.revoke_local_client(&event.platform, context);
                Self::activate_session(&event.platform, target, &mut state, &client).await;
                state.last_activity = Instant::now();
                state.message_count = 1;
                state.input_chars = event.text.encode_utf16().count();
                state.output_chars = text.encode_utf16().count();
                state.handoff.complete(&event.text, &text);
                activated = true;
            }
            let mut images = delivery.uploaded;
            let text = if activated {
                let media = super::human_turn::deliver_final_media(&client, sink, &result.text, &tool_results, delivery).await;
                images = media.images;
                observation["uploadedMedia"] = media.uploaded.into();
                observation["uploadFailures"] = media.failed.into();
                media.clean
            } else {
                STOPPED.to_owned()
            };
            let text = text.as_str();
            sink.finish_typing().await;
            let delivery_result = if let Some(turn) = turn {
                turn.finish(if activated { Outcome::Completed } else { Outcome::Stopped }, text, sink).await
            } else if activated {
                sink.emit_final_answer(text).await
            } else {
                sink.emit(json!({"type":"response", "text": text})).await
            };
            super::observe_response(sink, text, observation, images, delivery_result).await
        }.await;
        if !activated {
            let _ = client.shutdown().await;
        }
        outcome
    }
}
