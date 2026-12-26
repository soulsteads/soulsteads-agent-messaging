//! Bridge-level restart, mirrors, expiry and shutdown.

use super::{
    Bridge, Event, SessionRetentionPolicy, Sink, cleanup_expired_client, history_fingerprint,
    history_message, matrix_read,
};
use crate::{
    backend::Client,
    connectors::matrix_restart::{
        MATRIX_RESTART_ACK, has_restart_receipt, record_restart_receipt, resolve_restart_command,
    },
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

impl Bridge {
    pub(super) async fn restart_matrix(&self, event: &Event, context: &str, sink: &dyn Sink) -> Result<()> {
        if event.text.split_whitespace().count() != 1 {
            return sink
                .emit(json!({"type":"notice","text":"Usage: /restart"}))
                .await;
        }
        if event.id.is_empty() {
            return Ok(());
        }
        let receipt = PathBuf::from(format!("{}.restarts.json", self.store.0.display()));
        match has_restart_receipt(&receipt, &event.id) {
            Ok(true) => return Ok(()),
            Ok(false) => {},
            Err(_) => return sink.emit(json!({"type":"notice","text":"Restart unavailable: cannot verify the durable restart receipt."})).await,
        }
        let Some(command) = self
            .env
            .get("SOULSTEADS_MESSAGING_SYSTEMD_UNIT")
            .and_then(|unit| resolve_restart_command(unit))
        else {
            return sink.emit(json!({"type":"notice","text":"/restart is unavailable: SOULSTEADS_MESSAGING_SYSTEMD_UNIT must name an allowed .service unit."})).await;
        };
        let existing = self
            .sessions
            .lock()
            .await
            .get(&format!("matrix\0{context}"))
            .cloned();
        if let Some(existing) = existing
            && let Ok(mut state) = existing.try_lock()
            && state.mirror.take().is_some()
        {
            drop(state);
            sink.emit(json!({"type":"notice","text":"Mirror mode stopped."}))
                .await?;
        }
        if self
            .restart_pending
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return sink.emit(json!({"type":"notice","text":"A restart is being dispatched. Please continue after the service returns."})).await;
        }
        let Ok(_idle) = self.matrix_work.try_write() else {
            return sink.emit(json!({"type":"notice","text":"Cannot restart while a prompt, model command, or session initialization is active."})).await;
        };
        if !self.take_rate(event, sink).await? {
            return Ok(());
        }
        let Some(owned_sink) = sink.owned() else {
            return sink.emit(json!({"type":"notice","text":"Restart unavailable: this transport cannot retain its acknowledgement context."})).await;
        };
        self.restart_pending
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let ack = sink
            .emit(json!({"type":"notice","text":MATRIX_RESTART_ACK}))
            .await;
        if ack.is_err() || record_restart_receipt(&receipt, &event.id).is_err() {
            self.restart_pending
                .store(false, std::sync::atomic::Ordering::SeqCst);
            return sink.emit(json!({"type":"notice","text":"Restart was not dispatched: acknowledgement or durable receipt failed."})).await;
        }
        matrix_read(sink, &event.id).await;
        let dispatcher = self.restart_dispatcher.clone();
        let pending = self.restart_pending.clone();
        tokio::spawn(async move {
            if let Err(error) = dispatcher.dispatch(command).await {
                pending.store(false, std::sync::atomic::Ordering::SeqCst);
                let _ = owned_sink.emit(json!({"type":"notice","text":format!("Restart dispatch failed: {error}. The service was not confirmed restarted.")})).await;
            }
        });
        Ok(())
    }

    pub(super) fn mirror_interval(&self) -> Duration {
        Duration::from_secs(
            self.config["sessionPicker"]["mirrorIntervalSeconds"]
                .as_u64()
                .unwrap_or(60)
                .max(10),
        )
    }
    pub(super) async fn mirror_snapshot(&self, backend: &str, session: &Value) -> Result<Vec<Value>> {
        let cwd = session["cwd"].as_str().context("Invalid mirror project")?;
        if !self.configured_cwd_allows(backend, cwd)? {
            bail!("Configured agent home rejects a foreign session workspace");
        }
        let (client, _) = self.launch(backend, Path::new(cwd)).await?;
        let snapshot = client
            .load_session(
                session["sessionId"]
                    .as_str()
                    .context("Invalid mirror session")?,
                false,
            )
            .await;
        let _ = client.close_session().await;
        client.shutdown().await?;
        snapshot
    }
    pub async fn poll_mirrors(&self) -> Result<usize> {
        let conversations: Vec<_> = self.sessions.lock().await.values().cloned().collect();
        let mut updated = 0;
        for conversation in conversations {
            let snapshot = {
                let Ok(mut state) = conversation.try_lock() else {
                    continue;
                };
                let Some(mirror) = state.mirror.as_mut() else {
                    continue;
                };
                if mirror.next_poll > Instant::now() {
                    continue;
                }
                mirror.next_poll = Instant::now() + self.mirror_interval();
                mirror.clone()
            };
            let history = self
                .mirror_snapshot(&snapshot.backend, &snapshot.session)
                .await;
            let mut state = conversation.lock().await;
            let Some(mirror) = state
                .mirror
                .as_mut()
                .filter(|mirror| mirror.generation == snapshot.generation)
            else {
                continue;
            };
            match history {
                Ok(history) => {
                    let fingerprint = history_fingerprint(&history);
                    if mirror.fingerprint != fingerprint {
                        mirror.fingerprint = fingerprint;
                        snapshot.sink.emit(json!({"type":"response","text":history_message(&history,false).replacen("Recent history:","Mirror update:",1)})).await?;
                        updated += 1;
                    }
                }
                Err(_) => {
                    state.mirror = None;
                    snapshot.sink.emit(json!({"type":"response","text":"Mirror mode stopped: session history could not be loaded."})).await?;
                }
            }
        }
        Ok(updated)
    }
    /// Counts live-client invalidations committed after exact-backend store removal
    /// succeeds, including absent mappings and pending ACP cleanup. Cleanup retries
    /// do not increment the count. Zero disables the sweep.
    pub async fn expire(&self, retention: Duration) -> Result<usize> {
        if retention.is_zero() {
            return Ok(0);
        }
        self.expire_sessions(Instant::now(), |_, elapsed| elapsed >= retention)
            .await
    }

    /// Sweep the explicit startup policy using one monotonic time snapshot.
    /// Production supplies `Instant::now()`; deterministic callers can supply a
    /// synthetic snapshot without changing clocks, environment, or persisted state.
    /// Disabled platforms still retry retained owned cleanup, without invalidation.
    pub async fn expire_with_policy(
        &self,
        policy: &SessionRetentionPolicy,
        sweep_time: Instant,
    ) -> Result<usize> {
        self.expire_sessions(sweep_time, |platform, elapsed| {
            policy
                .minutes(platform)
                .is_some_and(|minutes| elapsed.as_secs_f64() / 60.0 >= minutes)
        })
        .await
    }

    pub(super) async fn expire_sessions(
        &self,
        sweep_time: Instant,
        is_stale: impl Fn(&str, Duration) -> bool,
    ) -> Result<usize> {
        let sessions = self
            .sessions
            .lock()
            .await
            .iter()
            .map(|(key, slot)| (key.clone(), slot.clone()))
            .collect::<Vec<_>>();
        let mut expired = 0;
        for (key, session) in sessions {
            let Some((platform, context)) = key.split_once('\0') else {
                continue;
            };
            if platform == "workspace" {
                continue;
            }
            let Ok(mut state) = session.try_lock() else {
                continue;
            };
            let Ok(mut cleanup) = session.expiry_cleanup.try_lock() else {
                continue;
            };
            if !cleanup_expired_client(&mut cleanup).await
                || !is_stale(
                    platform,
                    sweep_time
                        .checked_duration_since(state.last_activity)
                        .unwrap_or_default(),
                )
                || state.client.as_ref().is_none_or(Client::accepts_followups)
            {
                continue;
            }
            {
                let Ok(admission) = session.matrix_admission.try_lock() else {
                    continue;
                };
                if admission.direct_owner
                    || admission.turn.is_some()
                    || admission.control_pending
                    || admission.requests != 0
                {
                    continue;
                }
                self.revoke_local_client(platform, context);
                if let Err(error) = self.store.remove(platform, context, Some(&state.backend)) {
                    eprintln!("Session expiry mapping removal failed: {error}");
                    continue;
                }
                *cleanup = state.client.take();
                session.handoff_control.clear();
                state.handoff = Default::default();
                #[cfg(feature = "agent-network")]
                if let Some(tools) = state.agent_tools.take() {
                    tools.close();
                }
                state.mirror = None;
                state.message_count = 0;
                state.input_chars = 0;
                state.output_chars = 0;
            }
            expired += 1;
            cleanup_expired_client(&mut cleanup).await;
        }
        Ok(expired)
    }
    pub async fn shutdown(&self) -> Result<()> {
        if let Some(registry) = &self.owner_registry {
            #[cfg(feature = "agent-network")]
            if registry.has_distinct_stores() {
                registry.revoke_store(&self.store.0);
            } else {
                registry.revoke_all();
            }
            #[cfg(not(feature = "agent-network"))]
            registry.revoke_all();
        }
        let sessions = self
            .sessions
            .lock()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut failure = None;
        for session in sessions {
            #[cfg(unix)]
            let _workspace = session.workspace_gate.lock().await;
            let mut state = session.lock().await;
            #[cfg(feature = "agent-network")]
            if let Some(tools) = state.agent_tools.take() {
                tools.close();
            }
            let mut cleanup = session.expiry_cleanup.lock().await;
            cleanup_expired_client(&mut cleanup).await;
            state.mirror = None;
            #[cfg(unix)]
            if let Err(error) = session.retire_workspace_client(&mut state).await {
                failure.get_or_insert(error);
                continue;
            }
            if let Some(client) = state.client.take() {
                if let Err(error) = client.shutdown().await {
                    failure.get_or_insert(error);
                }
            }
        }
        failure.map_or(Ok(()), Err)
    }
}
