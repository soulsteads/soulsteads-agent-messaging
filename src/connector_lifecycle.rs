//! Internal connector task ownership. No configuration writer or public control
//! surface exists here: a caller must already own the admitted gateway binding.
//! A successful consumer exit is not evidence that in-flight turns drained.
//! Keep individual stop private until generation, identity and admission barriers
//! are implemented; current production calls only stop_all during shutdown.
use anyhow::{Result, ensure};
use futures_util::future::BoxFuture;
use std::{collections::BTreeMap, future::Future};
use tokio::sync::watch;

/// The logical binding, not a provider account or credential. Only fixed
/// provider labels and previously validated gateway agent IDs are registered.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct ConnectorKey {
    agent: String,
    platform: &'static str,
}

/// One stop signal per admitted consumer, retained for the entire process.
/// Registration cannot overwrite an existing generation; restart/replacement
/// is deliberately not supported until identity and in-flight work are bound.
#[derive(Default)]
pub(super) struct ConnectorStops {
    senders: BTreeMap<ConnectorKey, watch::Sender<bool>>,
}

impl ConnectorStops {
    pub(super) fn register(
        &mut self,
        agent: &str,
        platform: &'static str,
    ) -> Result<(ConnectorKey, watch::Receiver<bool>)> {
        let key = ConnectorKey {
            agent: agent.to_owned(),
            platform,
        };
        ensure!(
            !self.senders.contains_key(&key),
            "Duplicate connector lifecycle binding"
        );
        let (sender, receiver) = watch::channel(false);
        self.senders.insert(key.clone(), sender);
        Ok((key, receiver))
    }

    fn stop(&self, key: &ConnectorKey) -> bool {
        let Some(sender) = self.senders.get(key) else {
            return false;
        };
        sender.send_replace(true);
        true
    }

    pub(super) fn stop_all(&self) {
        for key in self.senders.keys() {
            self.stop(key);
        }
    }

    pub(super) fn is_stopping(&self, key: &ConnectorKey) -> bool {
        self.senders.get(key).is_some_and(|sender| *sender.borrow())
    }
}

pub(super) struct PreparedTask {
    connector: Option<ConnectorKey>,
    stop_observer: Option<watch::Receiver<bool>>,
    task: BoxFuture<'static, Result<()>>,
}

pub(super) struct TaskOutcome {
    pub(super) connector: Option<ConnectorKey>,
    pub(super) stop_requested_at_exit: bool,
    pub(super) result: Result<()>,
}

impl PreparedTask {
    pub(super) fn connector(
        key: ConnectorKey,
        stop_observer: watch::Receiver<bool>,
        task: impl Future<Output = Result<()>> + Send + 'static,
    ) -> Self {
        Self {
            connector: Some(key),
            stop_observer: Some(stop_observer),
            task: Box::pin(task),
        }
    }

    pub(super) fn maintenance(task: impl Future<Output = Result<()>> + Send + 'static) -> Self {
        Self {
            connector: None,
            stop_observer: None,
            task: Box::pin(task),
        }
    }

    pub(super) async fn run(self) -> TaskOutcome {
        let result = self.task.await;
        // Snapshot the stop request when the task returns, not when it is
        // reaped. A request delivered after completion cannot explain an exit.
        let stop_requested_at_exit = self
            .stop_observer
            .as_ref()
            .is_some_and(|receiver| *receiver.borrow());
        TaskOutcome {
            connector: self.connector,
            stop_requested_at_exit,
            result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use tokio::task::JoinSet;

    #[test]
    fn register_never_replaces_an_existing_binding() {
        let mut stops = ConnectorStops::default();
        let (first, rx) = stops.register("one", "slack").unwrap();
        let (second, other) = stops.register("two", "slack").unwrap();
        assert!(stops.register("one", "slack").is_err());
        assert!(stops.stop(&first));
        assert!(stops.is_stopping(&first));
        assert!(*rx.borrow());
        assert!(!stops.is_stopping(&second));
        assert!(!*other.borrow());
        stops.stop_all();
        assert!(*other.borrow());
    }

    #[tokio::test]
    async fn scoped_successful_stop_does_not_finish_shared_supervisor() {
        let mut stops = ConnectorStops::default();
        let (first, mut first_rx) = stops.register("one", "slack").unwrap();
        let (second, mut second_rx) = stops.register("one", "discord").unwrap();
        let mut tasks = JoinSet::new();
        let (settled, first_done) = tokio::sync::oneshot::channel();
        tasks.spawn(
            PreparedTask::connector(first.clone(), first_rx.clone(), async move {
                first_rx.changed().await?;
                assert!(*first_rx.borrow());
                let _ = settled.send(());
                Ok(())
            })
            .run(),
        );
        tasks.spawn(
            PreparedTask::connector(second.clone(), second_rx.clone(), async move {
                second_rx.changed().await?;
                assert!(*second_rx.borrow());
                Ok(())
            })
            .run(),
        );
        let (global_stop, stopped) = tokio::sync::oneshot::channel();
        {
            let supervisor = crate::supervise(
                std::iter::empty(),
                &mut tasks,
                async {
                    let _ = stopped.await;
                    Ok(())
                },
                Instant::now,
                true,
                &stops,
            );
            tokio::pin!(supervisor);
            assert!(stops.stop(&first));
            tokio::select! {
                result = &mut supervisor => panic!("one requested stop ended shared supervisor: {result:?}"),
                result = first_done => result.unwrap(),
            }
            // Allow the supervisor to actually reap that task; a spontaneous
            // or incorrectly classified exit would terminate it here.
            tokio::select! {
                result = &mut supervisor => panic!("shared supervisor ended: {result:?}"),
                _ = tokio::time::sleep(Duration::from_millis(25)) => {},
            }
            assert!(!stops.is_stopping(&second));
            global_stop.send(()).unwrap();
            supervisor.await.unwrap();
        }
        stops.stop_all();
        while let Some(outcome) = tasks.join_next().await {
            outcome.unwrap().result.unwrap();
        }
    }

    #[tokio::test]
    async fn a_late_stop_request_cannot_reclassify_a_completed_task() {
        let mut stops = ConnectorStops::default();
        let (key, rx) = stops.register("one", "slack").unwrap();
        let outcome = PreparedTask::connector(key.clone(), rx, async { Ok(()) })
            .run()
            .await;
        assert!(stops.stop(&key));
        assert!(!outcome.stop_requested_at_exit);
        let mut tasks = JoinSet::new();
        tasks.spawn(async { outcome });
        tokio::time::timeout(
            Duration::from_secs(1),
            crate::supervise(
                std::iter::empty(),
                &mut tasks,
                std::future::pending(),
                Instant::now,
                true,
                &stops,
            ),
        )
        .await
        .expect("late stop does not suppress exit")
        .unwrap();
    }

    #[tokio::test]
    async fn unexpected_exit_or_failed_retirement_still_ends_supervisor() {
        for requested in [false, true] {
            let mut stops = ConnectorStops::default();
            let (key, rx) = stops.register("one", "slack").unwrap();
            if requested {
                stops.stop(&key);
            }
            let mut tasks = JoinSet::new();
            tasks.spawn(
                PreparedTask::connector(key, rx, async move {
                    if requested {
                        anyhow::bail!("fixture consumer failed")
                    }
                    Ok(())
                })
                .run(),
            );
            let outcome = tokio::time::timeout(
                Duration::from_secs(1),
                crate::supervise(
                    std::iter::empty(),
                    &mut tasks,
                    std::future::pending(),
                    Instant::now,
                    true,
                    &stops,
                ),
            )
            .await
            .expect("unexpected exit or failure must remain terminal");
            assert_eq!(outcome.is_err(), requested);
        }
    }
}
