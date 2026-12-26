//! Telegram transport behind the existing HTTP connector API.
//!
//! `connectors::http::Platform` remains the public connector surface; these
//! modules hold its Telegram-specific mapping, media, outbound, and polling behavior.

pub(crate) mod inbound;
pub(crate) mod outbound;
pub(crate) mod skill_reviews;

use crate::{
    connectors::http::{Platform, PlatformSink},
    runtime::{Bridge, ConnectorHealth, Sink},
};
use anyhow::{Result, bail};
use serde_json::json;

pub(super) mod approval_menu;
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
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};

// Internal idle-only retirement probe. Not exposed to configuration or chat.
// The receiver belongs to the poller; a future supervisor must bind the
// checkpoint to the verified provider identity and await task termination.
// An update is acknowledged by a later polling offset, so returning the
// cursor does not itself acknowledge or replay anything.
#[derive(Debug, PartialEq, Eq)]
enum Retirement {
    Busy,
    Uncertain,
    Unsupported,
    Idle { next_offset: i64 },
}
struct RetirementRequest {
    /// Acknowledges acceptance at an idle boundary, not retirement itself.
    prepared: oneshot::Sender<()>,
    response: oneshot::Sender<Retirement>,
}
type RetirementRequests = mpsc::Receiver<RetirementRequest>;

/// A bounded, non-consuming check of the saved Telegram token. This does not
/// start a consumer, mutate webhook settings, or claim any messages.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Readiness {
    MissingCredential,
    CredentialOrConnectionFailed,
    WebhookConflict,
    VerifiedForPolling,
}

// Internal proof of a non-consuming check against the candidate provider.
// Never serialize or expose identity details through the readiness endpoint.
struct VerifiedBot {
    id: i64,
    origin: String,
}

async fn verify_bot(platform: &Platform) -> std::result::Result<VerifiedBot, Readiness> {
    if platform.token.trim().is_empty() {
        return Err(Readiness::MissingCredential);
    }
    let checked = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let (identity, acknowledged) = platform
            .api_with_telegram_ack("POST", "getMe", json!({}))
            .await
            .ok()?;
        let id = identity["id"].as_i64().filter(|id| *id > 0)?;
        if !acknowledged || identity["is_bot"] != true {
            return None;
        }
        let (webhook, acknowledged) = platform
            .api_with_telegram_ack("POST", "getWebhookInfo", json!({}))
            .await
            .ok()?;
        if !acknowledged {
            return None;
        }
        Some(if webhook["url"].as_str()?.is_empty() {
            let origin = url::Url::parse(&platform.base)
                .ok()?
                .origin()
                .ascii_serialization();
            Ok(VerifiedBot { id, origin })
        } else {
            Err(Readiness::WebhookConflict)
        })
    })
    .await;
    checked
        .ok()
        .flatten()
        .unwrap_or(Err(Readiness::CredentialOrConnectionFailed))
}

pub(super) async fn check_readiness(platform: &Platform) -> Readiness {
    match verify_bot(platform).await {
        Ok(_) => Readiness::VerifiedForPolling,
        Err(reason) => reason,
    }
}

// A candidate must be verified without polling or deleting its webhook. Bind
// the cursor to the existing admitted bot and exact provider origin; different
// identities cannot inherit a cursor or existing conversation state.
struct Replacement {
    platform: Platform,
    identity: VerifiedBot,
}

async fn prepare_replacement(current: &Platform, mut candidate: Platform) -> Option<Replacement> {
    if current.kind != "telegram" || candidate.kind != "telegram" || current.base != candidate.base
    {
        return None;
    }
    let identity = verify_bot(&candidate).await.ok()?;
    if current.bot.parse::<i64>().ok() != Some(identity.id) {
        return None;
    }
    candidate.bot = current.bot.clone();
    candidate.username = current.username.clone();
    Some(Replacement {
        platform: candidate,
        identity,
    })
}

impl Replacement {
    /// The caller must join the old consumer before using this binding. A
    /// prepared receipt, failure, or unknown cursor cannot start a replacement.
    fn resume(self, retirement: Retirement) -> Option<(Platform, PollStart)> {
        let Retirement::Idle { next_offset } = retirement else {
            return None;
        };
        Some((
            self.platform,
            PollStart::Resume(ResumeCursor {
                identity: self.identity,
                next_offset,
            }),
        ))
    }
}

struct ResumeCursor {
    identity: VerifiedBot,
    next_offset: i64,
}

enum PollStart {
    Boot,
    Resume(ResumeCursor),
}

/// One owner-admitted logical connector. Requests must be staged and
/// validated by the configuration editor; only an explicitly supplied owner
/// publication callback can persist a replacement after idle retirement.
#[derive(Clone)]
pub struct Control {
    requests: mpsc::Sender<ApplyRequest>,
    pending: Arc<AtomicBool>,
    retiring: Arc<AtomicBool>,
    verified: Arc<AtomicBool>,
    degraded: Arc<AtomicBool>,
    credential_write_uncertain: Arc<AtomicBool>,
}

pub struct ControlReceiver {
    requests: mpsc::Receiver<ApplyRequest>,
    retiring: Arc<AtomicBool>,
    verified: Arc<AtomicBool>,
    degraded: Arc<AtomicBool>,
    credential_write_uncertain: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlStatus {
    pub pending: bool,
    pub retiring: bool,
    pub polling_verified: bool,
    pub degraded: bool,
    pub credential_write_uncertain: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyOutcome {
    Busy,
    Stale,
    Unsupported,
    CandidateUnverified,
    Deferred,
    Starting,
    PersistenceFailed,
    PersistenceUncertain,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialPublication {
    Committed,
    Unchanged,
    Uncertain,
}
type PublishCredential = Box<dyn FnOnce() -> CredentialPublication + Send>;

struct ApplyRequest {
    token: String,
    still_current: Arc<dyn Fn() -> bool + Send + Sync>,
    publication: Option<PublishCredential>,
    response: oneshot::Sender<ApplyOutcome>,
    _pending: PendingApply,
}
struct PendingApply(Arc<AtomicBool>, Arc<AtomicBool>);
impl Drop for PendingApply {
    fn drop(&mut self) {
        self.1.store(false, Ordering::Release);
        self.0.store(false, Ordering::Release);
    }
}

pub fn control_channel() -> (Control, ControlReceiver) {
    let (requests, receiver) = mpsc::channel(1);
    let pending = Arc::new(AtomicBool::new(false));
    let retiring = Arc::new(AtomicBool::new(false));
    let verified = Arc::new(AtomicBool::new(false));
    let degraded = Arc::new(AtomicBool::new(false));
    let credential_write_uncertain = Arc::new(AtomicBool::new(false));
    (
        Control {
            requests,
            pending,
            retiring: retiring.clone(),
            verified: verified.clone(),
            degraded: degraded.clone(),
            credential_write_uncertain: credential_write_uncertain.clone(),
        },
        ControlReceiver {
            requests: receiver,
            retiring,
            verified,
            degraded,
            credential_write_uncertain,
        },
    )
}

impl Control {
    pub fn status(&self) -> ControlStatus {
        ControlStatus {
            pending: self.pending.load(Ordering::Acquire),
            retiring: self.retiring.load(Ordering::Acquire),
            polling_verified: self.verified.load(Ordering::Acquire),
            degraded: self.degraded.load(Ordering::Acquire),
            credential_write_uncertain: self.credential_write_uncertain.load(Ordering::Acquire),
        }
    }
    /// The caller supplies a saved, owner-reviewed candidate and a checker
    /// for the same manifest revision and runtime policy. A disconnected
    /// requester never owns the retirement once the consumer has accepted it.
    pub async fn apply_saved(
        &self,
        token: String,
        still_current: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> ApplyOutcome {
        self.request_apply(token, still_current, None).await
    }

    pub(crate) async fn apply_new(
        &self,
        token: String,
        still_current: Arc<dyn Fn() -> bool + Send + Sync>,
        publication: PublishCredential,
    ) -> ApplyOutcome {
        self.request_apply(token, still_current, Some(publication))
            .await
    }

    async fn request_apply(
        &self,
        token: String,
        still_current: Arc<dyn Fn() -> bool + Send + Sync>,
        publication: Option<PublishCredential>,
    ) -> ApplyOutcome {
        if self.degraded.load(Ordering::Acquire) {
            return ApplyOutcome::Unavailable;
        }
        if !crate::connectors::http::valid_telegram_token(&token) {
            return ApplyOutcome::CandidateUnverified;
        }
        if self
            .pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return ApplyOutcome::Busy;
        }
        let (response, result) = oneshot::channel();
        let request = ApplyRequest {
            token,
            still_current,
            publication,
            response,
            _pending: PendingApply(self.pending.clone(), self.retiring.clone()),
        };
        if self.requests.try_send(request).is_err() {
            return ApplyOutcome::Unavailable;
        }
        result.await.unwrap_or(ApplyOutcome::Unavailable)
    }
}

pub(super) fn control_supported(bridge: &Bridge) -> Result<bool> {
    Ok(skill_reviews::settings(&bridge.config)?.is_none()
        && !bridge
            .env
            .get("TELEGRAM_DROP_PENDING")
            .is_some_and(|value| value == "1"))
}

fn retired_start(current: &Platform, offset: i64) -> Result<PollStart> {
    Ok(PollStart::Resume(ResumeCursor {
        identity: VerifiedBot {
            id: current.bot.parse::<i64>()?,
            origin: url::Url::parse(&current.base)?
                .origin()
                .ascii_serialization(),
        },
        next_offset: offset,
    }))
}

async fn current_revision(check: &Arc<dyn Fn() -> bool + Send + Sync>) -> bool {
    let check = check.clone();
    tokio::task::spawn_blocking(move || check())
        .await
        .unwrap_or(false)
}

#[derive(Debug)]
struct PollingRetryExhausted;

impl std::fmt::Display for PollingRetryExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Telegram polling retry limit reached")
    }
}
impl std::error::Error for PollingRetryExhausted {}
#[derive(Debug)]
struct CredentialPublicationUncertain;
impl std::fmt::Display for CredentialPublicationUncertain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Telegram credential publication could not be confirmed")
    }
}
impl std::error::Error for CredentialPublicationUncertain {}

/// A known provider-local polling failure must not shut down unrelated
/// connectors. Keep the logical task alive until requested shutdown, but do
/// not restart an exhausted generation without a safely settled cursor.
pub(super) async fn run_controlled(
    platform: Platform,
    bridge: Arc<Bridge>,
    mut shutdown: watch::Receiver<bool>,
    control: ControlReceiver,
) -> Result<()> {
    let degraded = control.degraded.clone();
    let uncertain = control.credential_write_uncertain.clone();
    let observed_bridge = bridge.clone();
    let result = run_controlled_inner(platform, bridge, shutdown.clone(), control).await;
    if result.as_ref().is_err_and(|error| {
        error.is::<PollingRetryExhausted>() || error.is::<CredentialPublicationUncertain>()
    }) {
        // The inner supervisor and its poll/handler JoinSets have been
        // dropped; no further apply can be accepted by the closed receiver.
        // Do not mask panics, invariant errors, or unrelated failures.
        uncertain.store(
            result
                .as_ref()
                .is_err_and(|error| error.is::<CredentialPublicationUncertain>()),
            Ordering::Release,
        );
        degraded.store(true, Ordering::Release);
        observed_bridge.observe_connector("telegram", ConnectorHealth::Degraded);
        if uncertain.load(Ordering::Acquire) {
            eprintln!(
                "Telegram credential publication uncertain; connector stopped for safe recovery"
            );
        } else {
            eprintln!(
                "Telegram polling stopped after its retry limit; other connectors remain running"
            );
        }
        while !*shutdown.borrow_and_update() {
            if shutdown.changed().await.is_err() {
                break;
            }
        }
        observed_bridge.observe_connector("telegram", ConnectorHealth::Stopped);
        return Ok(());
    }
    observed_bridge.observe_connector(
        "telegram",
        if result.is_ok() {
            ConnectorHealth::Stopped
        } else {
            ConnectorHealth::Degraded
        },
    );
    result
}

/// Own one polling generation at a time. The JoinSet is retained even when
/// the HTTP caller disappears; dropping the supervisor aborts its child.
async fn run_controlled_inner(
    mut platform: Platform,
    bridge: Arc<Bridge>,
    shutdown: watch::Receiver<bool>,
    mut control: ControlReceiver,
) -> Result<()> {
    anyhow::ensure!(
        control_supported(&bridge)?,
        "Telegram live handoff unsupported"
    );
    anyhow::ensure!(
        platform.kind == "telegram" && platform.bot.parse::<i64>().is_ok_and(|id| id > 0),
        "Telegram live handoff requires an admitted bot identity"
    );
    struct ClearVerified(Arc<AtomicBool>);
    impl Drop for ClearVerified {
        fn drop(&mut self) {
            self.0.store(false, Ordering::Release);
        }
    }
    let _clear = ClearVerified(control.verified.clone());
    let mut start = PollStart::Boot;
    let mut generations = tokio::task::JoinSet::new();
    'generation: loop {
        if *shutdown.borrow() {
            return Ok(());
        }
        let (retire, requests) = mpsc::channel(1);
        let running = platform.clone();
        let bridge = bridge.clone();
        let mut stop = shutdown.clone();
        control.verified.store(false, Ordering::Release);
        bridge.observe_connector("telegram", ConnectorHealth::Starting);
        let verified = control.verified.clone();
        generations.spawn(async move {
            let mut handlers = tokio::task::JoinSet::new();
            poll_updates(
                running,
                bridge,
                &mut stop,
                &Arc::new(Semaphore::new(64)),
                &mut handlers,
                None,
                Some(requests),
                start,
                Some(verified),
            )
            .await
        });
        loop {
            let Some(request) = (tokio::select! {
                ended = generations.join_next() => {
                    control.verified.store(false, Ordering::Release);
                    return ended.expect("Telegram generation exists")?;
                },
                request = control.requests.recv() => request,
            }) else {
                return generations
                    .join_next()
                    .await
                    .expect("Telegram generation exists")?;
            };
            if !current_revision(&request.still_current).await {
                let _ = request.response.send(ApplyOutcome::Stale);
                continue;
            }
            let candidate = Platform::new("telegram", &platform.base, &request.token, "", "");
            let Some(candidate) = prepare_replacement(&platform, candidate).await else {
                let _ = request.response.send(ApplyOutcome::CandidateUnverified);
                continue;
            };
            if !current_revision(&request.still_current).await {
                let _ = request.response.send(ApplyOutcome::Stale);
                continue;
            }
            let (prepared, mut accepted) = oneshot::channel();
            let (response, mut decision) = oneshot::channel();
            if retire
                .send(RetirementRequest { prepared, response })
                .await
                .is_err()
            {
                let _ = request.response.send(ApplyOutcome::Unavailable);
                return generations
                    .join_next()
                    .await
                    .expect("Telegram generation exists")?;
            }
            // Do not time out or abandon the accepted handoff: the old poll
            // can return a cursor immediately before its receiver disappears.
            let outcome = tokio::select! {
                result = &mut accepted => {
                    if result.is_ok() { control.retiring.store(true, Ordering::Release); }
                    decision.await
                }
                result = &mut decision => result,
            };
            let Ok(decision) = outcome else {
                let _ = request.response.send(ApplyOutcome::Unavailable);
                return generations
                    .join_next()
                    .await
                    .expect("Telegram generation exists")?;
            };
            match decision {
                Retirement::Busy => {
                    let _ = request.response.send(ApplyOutcome::Busy);
                }
                Retirement::Unsupported => {
                    let _ = request.response.send(ApplyOutcome::Unsupported);
                }
                Retirement::Uncertain => {
                    let _ = request.response.send(ApplyOutcome::Deferred);
                }
                Retirement::Idle { next_offset } => {
                    generations
                        .join_next()
                        .await
                        .expect("Telegram generation exists")??;
                    control.verified.store(false, Ordering::Release);
                    if *shutdown.borrow() {
                        let _ = request.response.send(ApplyOutcome::Unavailable);
                        return Ok(());
                    }
                    if !current_revision(&request.still_current).await {
                        start = retired_start(&platform, next_offset)?;
                        let _ = request.response.send(ApplyOutcome::Stale);
                    } else {
                        // A long poll may have taken time to settle. For a new
                        // credential, recheck the same identity and polling mode
                        // immediately before the owner-only publication.
                        if request.publication.is_some()
                            && !verify_bot(&candidate.platform).await.is_ok_and(|identity| {
                                identity.id == candidate.identity.id
                                    && identity.origin == candidate.identity.origin
                            })
                        {
                            start = retired_start(&platform, next_offset)?;
                            let _ = request.response.send(ApplyOutcome::CandidateUnverified);
                            continue 'generation;
                        }
                        if *shutdown.borrow() {
                            let _ = request.response.send(ApplyOutcome::Unavailable);
                            return Ok(());
                        }
                        // Publication belongs to the service-owned handoff,
                        // not the HTTP client's lifetime. It occurs only once
                        // after a verified same-bot candidate and a joined idle poll.
                        let outcome = if let Some(publication) = request.publication {
                            tokio::task::spawn_blocking(publication)
                                .await
                                .unwrap_or(CredentialPublication::Uncertain)
                        } else {
                            CredentialPublication::Committed
                        };
                        match outcome {
                            CredentialPublication::Unchanged => {
                                start = retired_start(&platform, next_offset)?;
                                let _ = request.response.send(ApplyOutcome::PersistenceFailed);
                                continue 'generation;
                            }
                            CredentialPublication::Uncertain => {
                                control
                                    .credential_write_uncertain
                                    .store(true, Ordering::Release);
                                control.degraded.store(true, Ordering::Release);
                                let _ = request.response.send(ApplyOutcome::PersistenceUncertain);
                                return Err(CredentialPublicationUncertain.into());
                            }
                            CredentialPublication::Committed => {}
                        }
                        let (replacement, resume) = candidate
                            .resume(Retirement::Idle { next_offset })
                            .expect("idle handoff");
                        platform = replacement;
                        start = resume;
                        // A new task has not yet established its first polling
                        // response. Never call this connected or delivery-tested.
                        let _ = request.response.send(ApplyOutcome::Starting);
                    }
                    continue 'generation;
                }
            }
        }
    }
}

async fn next_retirement(requests: &mut Option<RetirementRequests>) -> Option<RetirementRequest> {
    match requests {
        Some(requests) => requests.recv().await,
        None => std::future::pending().await,
    }
}

fn reap_updates(tasks: &mut tokio::task::JoinSet<()>, uncertain: &AtomicBool) {
    while let Some(result) = tasks.try_join_next() {
        if result.is_err() {
            uncertain.store(true, Ordering::Release);
        }
    }
}

fn retirement_decision(supported: bool, idle: bool, uncertain: bool, offset: i64) -> Retirement {
    if !supported {
        Retirement::Unsupported
    } else if !idle {
        Retirement::Busy
    } else if uncertain {
        Retirement::Uncertain
    } else {
        Retirement::Idle {
            next_offset: offset,
        }
    }
}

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
        result = poll_updates(platform, bridge, shutdown, capacity, tasks, reviews, None, PollStart::Boot, None) => result,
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
    mut retirement: Option<RetirementRequests>,
    start: PollStart,
    verified: Option<Arc<AtomicBool>>,
) -> Result<()> {
    let drop_pending = bridge
        .env
        .get("TELEGRAM_DROP_PENDING")
        .is_some_and(|value| value == "1");
    if matches!(&start, PollStart::Resume(_)) {
        anyhow::ensure!(
            reviews.is_none() && !drop_pending,
            "Telegram handoff does not support auxiliary or destructive startup modes"
        );
    }
    // Keep one bounded lane for approvals so 64 permission-waiting
    // prompts cannot prevent their own approval or denial.
    let controls = Arc::new(Semaphore::new(1));
    // Separate from handler capacity; dropping this set stops sync on shutdown.
    let mut menu_worker = tokio::task::JoinSet::new();
    let menu_queue = (bridge.config["telegram"]["nativeCommands"] == true)
        .then(|| commands::MenuQueue::start(platform.clone(), &mut menu_worker));
    let has_choices =
        menu_queue.is_some() && !reviews.as_ref().is_some_and(|reviews| reviews.reviews_only);
    let has_approval_buttons =
        has_choices && bridge.config["telegram"]["interactivePermissions"] == true;
    let allowed_updates = if has_choices {
        json!(["message", "callback_query"])
    } else {
        json!(["message"])
    };
    let model_controls = Arc::new(Semaphore::new(8));

    let boot = matches!(&start, PollStart::Boot);
    let mut offset = match start {
        PollStart::Boot => {
            let _ = tokio::select! {
                _=shutdown.changed()=>return Ok(()),
                result=platform.api("POST","deleteWebhook",json!({"drop_pending_updates":drop_pending}))=>result,
            };
            0
        }
        PollStart::Resume(cursor) => {
            anyhow::ensure!(
                platform.bot.parse::<i64>().ok() == Some(cursor.identity.id)
                    && url::Url::parse(&platform.base)?
                        .origin()
                        .ascii_serialization()
                        == cursor.identity.origin,
                "Telegram handoff identity differs"
            );
            cursor.next_offset
        }
    };
    if boot && drop_pending {
        let pending = tokio::select! {
            _=shutdown.changed()=>return Ok(()),
            pending=platform.api("POST","getUpdates",json!({"timeout":0,"allowed_updates":allowed_updates}))=>pending,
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
    let uncertain = Arc::new(AtomicBool::new(false));
    // Do not retire a poller with untracked auxiliary activity or a destructive
    // startup policy. Future handoff support must explicitly handle these modes.
    let retire_supported = reviews.is_none() && !drop_pending;
    // One random scope per poller lifetime; never derive it from bot credentials or IDs.
    let connector_id = uuid::Uuid::new_v4();
    'telegram: loop {
        if *shutdown.borrow() {
            break;
        }
        reap_updates(tasks, &uncertain);
        let updates = {
            let poll = async {
                let (updates, acknowledged) = platform
                    .api_with_telegram_ack(
                        "POST",
                        "getUpdates",
                        json!({"offset":offset,"timeout":30,"allowed_updates":allowed_updates}),
                    )
                    .await?;
                if acknowledged && updates.is_array() {
                    bridge.observe_connector("telegram", ConnectorHealth::Connected);
                } else {
                    bridge.observe_connector("telegram", ConnectorHealth::Reconnecting);
                }
                anyhow::ensure!(
                    verified.is_none() || (acknowledged && updates.is_array()),
                    "Telegram polling response could not be verified"
                );
                Ok::<_, anyhow::Error>(updates)
            };
            tokio::pin!(poll);
            let mut pending_retirement: Option<oneshot::Sender<Retirement>> = None;
            loop {
                tokio::select! {
                    _ = shutdown.changed() => break 'telegram,
                    request = next_retirement(&mut retirement) => {
                        let Some(RetirementRequest { prepared, response: reply }) = request else { retirement = None; continue; };
                        if pending_retirement.as_ref().is_some_and(oneshot::Sender::is_closed) {
                            pending_retirement = None;
                        }
                        reap_updates(tasks, &uncertain);
                        reap_updates(&mut menu_worker, &uncertain);
                        // Empty handlers includes model callbacks; once they're reaped,
                        // nothing can enqueue new menu work until we take another batch.
                        let idle = tasks.is_empty()
                            && menu_queue.as_ref().is_none_or(commands::MenuQueue::is_idle)
                            && pending_retirement.is_none();
                        let decision = retirement_decision(retire_supported, idle, uncertain.load(Ordering::Acquire), offset);
                        if matches!(decision, Retirement::Idle { .. }) {
                            // Do not cancel a live long poll. Its completion is
                            // the only local evidence that no request remains in flight.
                            if !reply.is_closed() && prepared.send(()).is_ok() {
                                pending_retirement = Some(reply);
                            }
                        } else {
                            let _ = reply.send(decision);
                        }
                    },
                    updates = &mut poll => {
                        if let Some(reply) = pending_retirement.take() {
                            // Do not claim any newly returned updates. Telegram
                            // confirms an update only on a higher offset; the
                            // next generation must resume from this exact cursor.
                            let decision = if updates.as_ref().is_ok_and(serde_json::Value::is_array) {
                                Retirement::Idle { next_offset: offset }
                            } else { Retirement::Uncertain };
                            let idle = matches!(decision, Retirement::Idle { .. });
                            if reply.send(decision).is_ok() && idle {
                                // The controller joins this poller before publishing a
                                // credential. Close and join its now-idle menu worker too.
                                drop(menu_queue);
                                while let Some(worker) = menu_worker.join_next().await {
                                    worker?;
                                }
                                break 'telegram;
                            }
                            // Refusal or canceled request: process the original batch normally.
                        }
                        break updates;
                    },
                }
            }
        };
        if let Some(status) = &verified {
            status.store(
                updates.as_ref().is_ok_and(serde_json::Value::is_array),
                Ordering::Release,
            );
        }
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
                        if approval_menu::is_approval(query) {
                            if has_approval_buttons {
                                let permit = tokio::select! {
                                    _ = shutdown.changed() => break 'telegram,
                                    permit = controls.clone().acquire_owned() => permit.expect("Telegram control semaphore remains open"),
                                };
                                let platform = platform.clone();
                                let bridge = bridge.clone();
                                let query = query.clone();
                                tasks.spawn(async move {
                                    let _permit = permit;
                                    approval_menu::click(&platform, &bridge, &query).await;
                                });
                            }
                            if let Some(id) = update_id {
                                offset = offset.max(id.saturating_add(1));
                            }
                            continue;
                        }
                        if let Some(id) = update_id {
                            offset = offset.max(id.saturating_add(1));
                        }
                        if has_choices
                            && let Ok(permit) = model_controls.clone().try_acquire_owned()
                        {
                            let platform = platform.clone();
                            let bridge = bridge.clone();
                            let query = query.clone();
                            tasks.spawn(async move {
                                let _permit = permit;
                                model_menu::click(&platform, &bridge, &query).await;
                            });
                        }
                        continue;
                    }
                    let control = if let Some(event) = inbound::map(&platform, update) {
                        crate::runtime::telegram_approval_control(&event)
                            || (bridge.scoped_handoff_cancellation(&event).await
                                && inbound::admit(&platform, &bridge, update).await?.is_some())
                    } else {
                        false
                    };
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
                    let uncertain = uncertain.clone();
                    tasks.spawn(RECEIPT_SCOPE.scope(scope, async move {
                        let _permit = permit;
                        let event = match platform.prepare(&bridge, &update).await {
                            Ok(Some(event)) => event,
                            Ok(None) => {
                                observe(scope, "update_not_dispatched");
                                return;
                            }
                            Err(_) => {
                                uncertain.store(true, Ordering::Release);
                                observe(scope, "prepare_failed");
                                return;
                            }
                        };
                        if let Some(queue) = menu_queue
                            && let Some(target) =
                                commands::private_menu_target(&update, &event.room)
                        {
                            // Full queues and Telegram registration failures never block a turn.
                            queue.try_sync(target);
                        }
                        observe(scope, "handler_started");
                        let sink = PlatformSink::new(platform, event.clone())
                            .with_telegram_approval_buttons(has_approval_buttons)
                            .with_thread_isolation(crate::config::boolean(
                                &bridge.config[&event.platform],
                                "threadIsolation",
                            ));
                        let body = update.get("message").filter(|body| body.is_object()).unwrap_or(&update);
                        let result = if body["caption"].is_string()
                            || crate::core::attachments(body).as_array().is_some_and(|files| !files.is_empty())
                        {
                            bridge.handle_telegram_attachment(event, &sink).await
                        } else {
                            bridge.handle(event, &sink).await
                        };
                        if result.is_err() {
                            uncertain.store(true, Ordering::Release);
                        }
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
                bridge.observe_connector("telegram", ConnectorHealth::Reconnecting);
                failures += 1;
                if failures >= 10 {
                    return Err(PollingRetryExhausted.into());
                }
                let delay = std::time::Duration::from_secs((1u64 << failures.min(5)).min(30));
                tokio::select! { _=shutdown.changed()=>break, _=tokio::time::sleep(delay)=>{} }
            }
        }
        reap_updates(tasks, &uncertain);
    }
    Ok(())
}

#[cfg(test)]
mod retirement_tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::{Request, State},
        routing::any,
    };
    use std::{
        collections::BTreeMap, future::IntoFuture, sync::atomic::AtomicUsize, time::Duration,
    };
    use tokio::sync::Notify;

    #[derive(Clone, Default)]
    struct Fixture {
        polls: Arc<AtomicUsize>,
        last_offset: Arc<std::sync::Mutex<i64>>,
        waiting: Arc<Notify>,
        release_poll: Arc<Notify>,
    }

    async fn endpoint(State(fixture): State<Fixture>, request: Request) -> Json<serde_json::Value> {
        let path = request.uri().path().to_owned();
        let bytes = axum::body::to_bytes(request.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        let result = if path.ends_with("deleteWebhook") {
            assert_eq!(body["drop_pending_updates"], false);
            json!(true)
        } else if path.ends_with("getUpdates") {
            *fixture.last_offset.lock().unwrap() = body["offset"].as_i64().unwrap_or_default();
            if fixture.polls.fetch_add(1, Ordering::SeqCst) == 0 {
                // A deliberately ineligible update: no model or media is contacted.
                json!([{ "update_id": 42, "message": { "message_id":42,"chat":{"id":9,"type":"private"},"from":{"id":8},"text":"fixture" } }])
            } else {
                fixture.waiting.notify_one();
                fixture.release_poll.notified().await;
                // Unclaimed batch; retirement must preserve offset 43, not 44.
                json!([{ "update_id": 43, "message": { "message_id":43,"chat":{"id":9,"type":"private"},"from":{"id":8},"text":"not claimed" } }])
            }
        } else {
            panic!("unexpected fake provider operation")
        };
        Json(json!({"ok":true,"result":result}))
    }

    async fn request(tx: &mpsc::Sender<RetirementRequest>) -> Retirement {
        let (reply, response) = oneshot::channel();
        let (prepared, _prepared) = oneshot::channel();
        tx.send(RetirementRequest {
            prepared,
            response: reply,
        })
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(2), response)
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn public_readiness_refuses_untrusted_token_path_syntax_before_network() {
        for malformed in [
            "123:../foo",
            "123:abc/def",
            "x:abc",
            "123:",
            "123:abc?query",
            "123:a\n",
        ] {
            assert_eq!(
                crate::connectors::http::test_telegram_readiness(malformed).await,
                Readiness::CredentialOrConnectionFailed
            );
        }
        assert_eq!(
            crate::connectors::http::test_telegram_readiness("").await,
            Readiness::MissingCredential
        );
    }

    #[tokio::test]
    async fn readiness_is_non_consuming_and_requires_verified_bot_and_webhook_state() {
        for (identity, webhook, expected, count) in [
            (
                json!({"ok":true,"result":{"is_bot":true,"id":11}}),
                json!({"ok":true,"result":{"url":""}}),
                Readiness::VerifiedForPolling,
                2,
            ),
            (
                json!({"ok":true,"result":{"is_bot":true,"id":11}}),
                json!({"ok":true,"result":{"url":"https://example.invalid/webhook"}}),
                Readiness::WebhookConflict,
                2,
            ),
            (
                json!({"ok":false,"error_code":401}),
                json!({}),
                Readiness::CredentialOrConnectionFailed,
                1,
            ),
            (
                json!({"result":{"is_bot":true,"id":11}}),
                json!({}),
                Readiness::CredentialOrConnectionFailed,
                1,
            ),
            (
                json!({"ok":true,"result":{"is_bot":true,"id":11}}),
                json!({"ok":true,"result":{}}),
                Readiness::CredentialOrConnectionFailed,
                2,
            ),
        ] {
            let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let seen = calls.clone();
            let server = Router::new().fallback(any(move |request: Request| {
                let identity = identity.clone();
                let webhook = webhook.clone();
                let seen = seen.clone();
                async move {
                    let path = request.uri().path().rsplit('/').next().unwrap().to_owned();
                    seen.lock().unwrap().push(path.clone());
                    Json(match path.as_str() {
                        "getMe" => identity,
                        "getWebhookInfo" => webhook,
                        _ => panic!("readiness made a consuming request"),
                    })
                }
            }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(axum::serve(listener, server).into_future());
            assert_eq!(
                check_readiness(&Platform::new("telegram", &base, "fixture", "", "")).await,
                expected
            );
            assert_eq!(calls.lock().unwrap().len(), count);
            if count == 2 {
                assert_eq!(*calls.lock().unwrap(), vec!["getMe", "getWebhookInfo"]);
            }
            assert_eq!(
                check_readiness(&Platform::new("telegram", &base, "", "", "")).await,
                Readiness::MissingCredential
            );
            assert_eq!(calls.lock().unwrap().len(), count);
            server.abort();
        }
    }

    #[derive(Clone, Default)]
    struct HandoffFixture {
        calls: Arc<std::sync::Mutex<Vec<(String, String, Option<i64>)>>>,
        old_polls: Arc<AtomicUsize>,
        new_polls: Arc<AtomicUsize>,
        old_waiting: Arc<Notify>,
        old_release: Arc<Notify>,
        new_waiting: Arc<Notify>,
    }

    async fn handoff_endpoint(
        State(fixture): State<HandoffFixture>,
        request: Request,
    ) -> Json<serde_json::Value> {
        let parts = request
            .uri()
            .path()
            .trim_start_matches('/')
            .split('/')
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let [token, action] = parts.as_slice() else {
            panic!("invalid fixture path")
        };
        let bytes = axum::body::to_bytes(request.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        fixture.calls.lock().unwrap().push((
            token.clone(),
            action.clone(),
            body["offset"].as_i64(),
        ));
        let result = match action.as_str() {
            "getMe" if ["botbad", "bot99:bad"].contains(&token.as_str()) => {
                return Json(json!({"ok":false,"error_code":401}));
            }
            "getMe" => {
                json!({"id":if ["botwrong","bot99:wrong"].contains(&token.as_str()) { 100 } else { 99 },"is_bot":true,"username":"fixture"})
            }
            "getWebhookInfo" => {
                json!({"url":if ["botwebhook","bot99:webhook"].contains(&token.as_str()) {"https://example.invalid/webhook"} else {""}})
            }
            "deleteWebhook" if token == "botold" => json!(true),
            "getUpdates" if token == "botold" => {
                if fixture.old_polls.fetch_add(1, Ordering::SeqCst) == 0 {
                    json!([{"update_id":42,"message":{"message_id":42,"chat":{"id":9,"type":"private"},"from":{"id":8},"text":"old"}}])
                } else {
                    fixture.old_waiting.notify_one();
                    fixture.old_release.notified().await;
                    json!([{"update_id":43,"message":{"message_id":43,"chat":{"id":9,"type":"private"},"from":{"id":8},"text":"unclaimed"}}])
                }
            }
            "getUpdates" if ["botnew", "bot99:new"].contains(&token.as_str()) => {
                if fixture.new_polls.fetch_add(1, Ordering::SeqCst) == 0 {
                    json!([{"update_id":43,"message":{"message_id":43,"chat":{"id":9,"type":"private"},"from":{"id":8},"text":"next"}}])
                } else {
                    fixture.new_waiting.notify_one();
                    std::future::pending::<serde_json::Value>().await
                }
            }
            _ => panic!("candidate attempted an unexpected consuming operation"),
        };
        Json(json!({"ok":true,"result":result}))
    }

    #[tokio::test]
    async fn verified_same_identity_handoff_resumes_exact_cursor_without_bootstrap() {
        let fixture = HandoffFixture::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(
            axum::serve(
                listener,
                Router::new()
                    .fallback(any(handoff_endpoint))
                    .with_state(fixture.clone()),
            )
            .into_future(),
        );
        let old = Platform::new("telegram", &base, "old", "99", "fixture");
        let directory = tempfile::tempdir().unwrap();
        let config = crate::config::load(&json!({"telegram":{"allowedUsers":["7"]},"sessionStorePath":directory.path().join("sessions.json")}).to_string(), &BTreeMap::new()).unwrap();
        let bridge = Arc::new(
            Bridge::new(config, BTreeMap::new(), directory.path().join("sessions")).unwrap(),
        );
        let (_stop, mut old_shutdown) = watch::channel(false);
        let (tx, rx) = mpsc::channel(1);
        let running = old.clone();
        let old_bridge = bridge.clone();
        let old_task = tokio::spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            let result = poll_updates(
                running,
                old_bridge,
                &mut old_shutdown,
                &Arc::new(Semaphore::new(64)),
                &mut tasks,
                None,
                Some(rx),
                PollStart::Boot,
                None,
            )
            .await;
            assert!(tasks.is_empty());
            result
        });
        tokio::time::timeout(Duration::from_secs(2), fixture.old_waiting.notified())
            .await
            .unwrap();
        for token in ["bad", "wrong", "webhook"] {
            assert!(
                prepare_replacement(&old, Platform::new("telegram", &base, token, "", ""))
                    .await
                    .is_none()
            );
        }
        let candidate = prepare_replacement(&old, Platform::new("telegram", &base, "new", "", ""))
            .await
            .unwrap();
        assert_eq!(fixture.old_polls.load(Ordering::SeqCst), 2);
        assert_eq!(fixture.new_polls.load(Ordering::SeqCst), 0);
        let retired = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let (reply, response) = oneshot::channel();
                let (prepared, accepted) = oneshot::channel();
                tx.send(RetirementRequest {
                    prepared,
                    response: reply,
                })
                .await
                .unwrap();
                if accepted.await.is_ok() {
                    fixture.old_release.notify_one();
                    break response.await.unwrap();
                }
                assert_eq!(response.await.unwrap(), Retirement::Busy);
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(retired, Retirement::Idle { next_offset: 43 });
        tokio::time::timeout(Duration::from_secs(2), old_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let (replacement, start) = candidate.resume(retired).unwrap();
        let (stop, mut shutdown) = watch::channel(false);
        let new_task = tokio::spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            poll_updates(
                replacement,
                bridge,
                &mut shutdown,
                &Arc::new(Semaphore::new(64)),
                &mut tasks,
                None,
                None,
                start,
                None,
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(2), fixture.new_waiting.notified())
            .await
            .unwrap();
        let calls = fixture.calls.lock().unwrap().clone();
        assert_eq!(
            calls
                .iter()
                .filter(|(_, op, _)| op == "deleteWebhook")
                .count(),
            1
        );
        let new_offsets = calls
            .iter()
            .filter(|(token, op, _)| token == "botnew" && op == "getUpdates")
            .map(|(_, _, offset)| *offset)
            .collect::<Vec<_>>();
        assert_eq!(new_offsets, vec![Some(43), Some(44)]);
        assert_eq!(fixture.old_polls.load(Ordering::SeqCst), 2);
        assert!(
            calls
                .iter()
                .filter(
                    |(token, _, _)| ["botbad", "botwrong", "botwebhook"].contains(&token.as_str())
                )
                .all(|(_, op, _)| ["getMe", "getWebhookInfo"].contains(&op.as_str()))
        );
        stop.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(2), new_task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn controlled_consumer_owns_retirement_after_requester_disconnects_and_checks_revision() {
        for stale in [false, true] {
            let fixture = HandoffFixture::default();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(
                axum::serve(
                    listener,
                    Router::new()
                        .fallback(any(handoff_endpoint))
                        .with_state(fixture.clone()),
                )
                .into_future(),
            );
            let directory = tempfile::tempdir().unwrap();
            let config = crate::config::load(&json!({"telegram":{"allowedUsers":["7"]},"sessionStorePath":directory.path().join("sessions.json")}).to_string(), &BTreeMap::new()).unwrap();
            let bridge = Arc::new(
                Bridge::new(config, BTreeMap::new(), directory.path().join("sessions")).unwrap(),
            );
            let (control, receiver) = control_channel();
            let (stop, shutdown) = watch::channel(false);
            let old = Platform::new("telegram", &base, "old", "99", "fixture");
            let runner = tokio::spawn(run_controlled(old, bridge, shutdown, receiver));
            tokio::time::timeout(Duration::from_secs(2), fixture.old_waiting.notified())
                .await
                .unwrap();
            assert!(control.status().polling_verified);
            assert_eq!(
                control
                    .apply_saved("99:wrong".into(), Arc::new(|| true))
                    .await,
                ApplyOutcome::CandidateUnverified
            );
            assert_eq!(fixture.new_polls.load(Ordering::SeqCst), 0);
            let revision = Arc::new(AtomicBool::new(true));
            let check = revision.clone();
            let owner = control.clone();
            let applying = tokio::spawn(async move {
                owner
                    .apply_saved(
                        "99:new".into(),
                        Arc::new(move || check.load(Ordering::Acquire)),
                    )
                    .await
            });
            tokio::time::timeout(Duration::from_secs(2), async {
                while !control.status().retiring {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            assert!(control.status().pending);
            assert_eq!(
                control
                    .apply_saved("99:new".into(), Arc::new(|| true))
                    .await,
                ApplyOutcome::Busy
            );
            assert_eq!(fixture.new_polls.load(Ordering::SeqCst), 0);
            if stale {
                revision.store(false, Ordering::Release);
            } else {
                // Losing the requester must not strand an accepted old generation.
                applying.abort();
            }
            fixture.old_release.notify_one();
            if stale {
                assert_eq!(applying.await.unwrap(), ApplyOutcome::Stale);
                tokio::time::timeout(Duration::from_secs(2), fixture.old_waiting.notified())
                    .await
                    .unwrap();
                assert_eq!(fixture.new_polls.load(Ordering::SeqCst), 0);
                assert_eq!(fixture.old_polls.load(Ordering::SeqCst), 3);
            } else {
                tokio::time::timeout(Duration::from_secs(2), fixture.new_waiting.notified())
                    .await
                    .unwrap();
                assert_eq!(fixture.old_polls.load(Ordering::SeqCst), 2);
                assert!(control.status().polling_verified);
            }
            assert!(!control.status().pending);
            let calls = fixture.calls.lock().unwrap().clone();
            assert_eq!(
                calls
                    .iter()
                    .filter(|(_, op, _)| op == "deleteWebhook")
                    .count(),
                1
            );
            let resumed = calls
                .iter()
                .filter(|(token, op, _)| {
                    op == "getUpdates" && token == if stale { "botold" } else { "bot99:new" }
                })
                .map(|(_, _, offset)| *offset)
                .collect::<Vec<_>>();
            assert_eq!(
                resumed,
                if stale {
                    vec![Some(0), Some(43), Some(43)]
                } else {
                    vec![Some(43), Some(44)]
                }
            );
            stop.send(true).unwrap();
            tokio::time::timeout(Duration::from_secs(2), runner)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(!control.status().polling_verified);
            server.abort();
        }
    }

    #[tokio::test]
    async fn uncertain_credential_publication_never_starts_or_replays_a_poller() {
        let fixture = HandoffFixture::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(
            axum::serve(
                listener,
                Router::new()
                    .fallback(any(handoff_endpoint))
                    .with_state(fixture.clone()),
            )
            .into_future(),
        );
        let directory = tempfile::tempdir().unwrap();
        let config=crate::config::load(&json!({"telegram":{"allowedUsers":["7"]},"sessionStorePath":directory.path().join("sessions.json")}).to_string(), &BTreeMap::new()).unwrap();
        let bridge = Arc::new(
            Bridge::new(config, BTreeMap::new(), directory.path().join("sessions")).unwrap(),
        );
        let (control, receiver) = control_channel();
        let (stop, shutdown) = watch::channel(false);
        let old = Platform::new("telegram", &base, "old", "99", "fixture");
        let runner = tokio::spawn(run_controlled(old, bridge.clone(), shutdown, receiver));
        tokio::time::timeout(Duration::from_secs(2), fixture.old_waiting.notified())
            .await
            .unwrap();
        let owner = control.clone();
        let applying = tokio::spawn(async move {
            owner
                .apply_new(
                    "99:new".into(),
                    Arc::new(|| true),
                    Box::new(|| CredentialPublication::Uncertain),
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            while !control.status().retiring {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        fixture.old_release.notify_one();
        assert_eq!(applying.await.unwrap(), ApplyOutcome::PersistenceUncertain);
        assert!(control.status().degraded && control.status().credential_write_uncertain);
        assert_eq!(fixture.new_polls.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.old_polls.load(Ordering::SeqCst), 2);
        assert!(
            !runner.is_finished(),
            "Uncertain publication must park only this connector"
        );
        assert_eq!(
            control
                .apply_saved("99:new".into(), Arc::new(|| true))
                .await,
            ApplyOutcome::Unavailable
        );
        stop.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(2), runner)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        server.abort();
    }

    #[test]
    fn untracked_activity_or_uncertainty_never_yields_a_cursor() {
        assert_eq!(
            retirement_decision(false, true, false, 43),
            Retirement::Unsupported
        );
        assert_eq!(
            retirement_decision(true, true, true, 43),
            Retirement::Uncertain
        );
        assert_eq!(
            retirement_decision(true, false, false, 43),
            Retirement::Busy
        );
    }

    #[tokio::test]
    async fn idle_retirement_refuses_active_work_and_preserves_next_cursor() {
        let fixture = Fixture::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(
            axum::serve(
                listener,
                Router::new()
                    .fallback(any(endpoint))
                    .with_state(fixture.clone()),
            )
            .into_future(),
        );
        let directory = tempfile::tempdir().unwrap();
        let config = crate::config::load(&json!({"telegram":{"allowedUsers":["7"]},"sessionStorePath":directory.path().join("sessions.json")}).to_string(), &BTreeMap::new()).unwrap();
        let bridge = Arc::new(
            Bridge::new(config, BTreeMap::new(), directory.path().join("sessions")).unwrap(),
        );
        let platform = Platform::new("telegram", &base, "fixture", "99", "bridge");
        let (_stop, mut shutdown) = watch::channel(false);
        let (tx, rx) = mpsc::channel(1);
        let (settle, held) = oneshot::channel();
        let mut tasks = tokio::task::JoinSet::new();
        // Simulate one existing update handler awaiting settlement; the actual
        // loop must not cancel this handler or its current provider poll.
        tasks.spawn(async move {
            held.await.unwrap();
        });
        let runner = tokio::spawn(async move {
            let result = poll_updates(
                platform,
                bridge,
                &mut shutdown,
                &Arc::new(Semaphore::new(64)),
                &mut tasks,
                None,
                Some(rx),
                PollStart::Boot,
                None,
            )
            .await;
            assert!(tasks.is_empty());
            result
        });
        tokio::time::timeout(Duration::from_secs(2), fixture.waiting.notified())
            .await
            .unwrap();
        assert_eq!(*fixture.last_offset.lock().unwrap(), 43);
        assert_eq!(request(&tx).await, Retirement::Busy);
        assert_eq!(
            fixture.polls.load(Ordering::SeqCst),
            2,
            "busy refusal keeps the existing poll"
        );
        settle.send(()).unwrap();
        // A task may settle between requests; until reaped, Busy is honest.
        let decision = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let (reply, mut response) = oneshot::channel();
                let (prepared, accepted) = oneshot::channel();
                tx.send(RetirementRequest {
                    prepared,
                    response: reply,
                })
                .await
                .unwrap();
                if accepted.await.is_ok() {
                    // Explicit admission at idle is not a completion receipt.
                    assert!(matches!(
                        response.try_recv(),
                        Err(oneshot::error::TryRecvError::Empty)
                    ));
                    fixture.release_poll.notify_one();
                    break response.await.unwrap();
                }
                assert_eq!(response.await.unwrap(), Retirement::Busy);
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(decision, Retirement::Idle { next_offset: 43 });
        tokio::time::timeout(Duration::from_secs(2), runner)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(fixture.polls.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn canceled_idle_retirement_keeps_processing_the_original_poll() {
        let fixture = Fixture::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(
            axum::serve(
                listener,
                Router::new()
                    .fallback(any(endpoint))
                    .with_state(fixture.clone()),
            )
            .into_future(),
        );
        let directory = tempfile::tempdir().unwrap();
        let config = crate::config::load(&json!({"telegram":{"allowedUsers":["7"]},"sessionStorePath":directory.path().join("sessions.json")}).to_string(), &BTreeMap::new()).unwrap();
        let bridge = Arc::new(
            Bridge::new(config, BTreeMap::new(), directory.path().join("sessions")).unwrap(),
        );
        let platform = Platform::new("telegram", &base, "fixture", "99", "bridge");
        let (stop, mut shutdown) = watch::channel(false);
        let (tx, rx) = mpsc::channel(1);
        let runner = tokio::spawn(async move {
            let mut tasks = tokio::task::JoinSet::new();
            poll_updates(
                platform,
                bridge,
                &mut shutdown,
                &Arc::new(Semaphore::new(64)),
                &mut tasks,
                None,
                Some(rx),
                PollStart::Boot,
                None,
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(2), fixture.waiting.notified())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let (reply, response) = oneshot::channel();
                let (prepared, accepted) = oneshot::channel();
                tx.send(RetirementRequest {
                    prepared,
                    response: reply,
                })
                .await
                .unwrap();
                if accepted.await.is_ok() {
                    // Cancel the operator request while the real poll is still pending.
                    drop(response);
                    fixture.release_poll.notify_one();
                    break;
                }
                assert_eq!(response.await.unwrap(), Retirement::Busy);
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(2), fixture.waiting.notified())
            .await
            .unwrap();
        assert_eq!(fixture.polls.load(Ordering::SeqCst), 3);
        assert_eq!(
            *fixture.last_offset.lock().unwrap(),
            44,
            "canceled retirement did not discard the returned batch"
        );
        stop.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(2), runner)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        server.abort();
    }
}
