//! Read-only projection of the negotiated Harness goal-status extension.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

pub(crate) const KEY: &str = "soulsteads/goal-status";
pub(crate) const METHOD: &str = "_soulsteads/goal-status";
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

pub(crate) fn capability() -> Value {
    json!({"version": 1})
}

macro_rules! wire_enum {
    ($name:ident { $($variant:ident),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
        #[serde(rename_all = "snake_case")]
        enum $name { $($variant),+ }
    };
}

wire_enum!(Disposition {
    Runnable,
    Waiting,
    Blocked,
    Cancelled,
    Verified
});
wire_enum!(Observation {
    Current,
    Historical,
    Unavailable
});
wire_enum!(Review {
    Pending,
    ChangesRequested,
    Approved
});
wire_enum!(Artifact {
    NotConfigured,
    Pending,
    Verified,
    Changed,
    Unavailable
});
wire_enum!(Actor {
    Worker,
    IndependentReviewer,
    Operator,
    None
});
wire_enum!(Action {
    Work,
    ReviewSubmission,
    CloseIssue,
    CorrectSubmission,
    InspectPermissions,
    ReviewChangedArtifact,
    ReconcileEffects,
    InspectWorkboard,
    InspectVerifier,
    None,
});
wire_enum!(Reason {
    GoalAwaitingReview,
    GoalPermissionRequired,
    GoalReviewAuthorityLost,
    GoalWriterCatalogUnavailable,
    GoalEvidenceStale,
    GoalEvidenceUnavailable,
    GoalWrongIdentity,
    GoalCanceled,
    GoalCancelled,
    GoalUnknownEffect,
    GoalInitialDispatchUnconfirmed,
    GoalCorrectionDispatchUnconfirmed,
    GoalCorrectionProposalUnexecuted,
    GoalCorrectionReopenConfirmed,
    GoalArtifactChanged,
    GoalArtifactEvidenceUnavailable,
    GoalTerminalEvidenceChanged,
    GoalVerified,
    GoalInconclusiveReply,
    GoalBlocked,
    GoalNoActionableWork,
    GoalNoProgress,
    GoalLimits,
    GoalUncertain,
    GoalRunFailed,
});

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Budget {
    deadline_ms: u64,
    requests_reserved: u32,
    max_requests: u32,
    tools_reserved: u32,
    max_tools: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Projection {
    #[serde(skip_serializing)]
    version: u8,
    #[serde(skip_serializing)]
    session_id: String,
    #[serde(skip_serializing)]
    run_id: String,
    #[serde(skip_serializing)]
    ordinal: u64,
    goal_id: String,
    goal_revision: u64,
    disposition: Disposition,
    worker: String,
    project: String,
    issue_key: String,
    observation: Observation,
    #[serde(skip_serializing_if = "Option::is_none")]
    observed_at_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    issue_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    submission_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    submission_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review: Option<Review>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reviewer: Option<String>,
    artifact: Artifact,
    #[serde(skip_serializing_if = "Option::is_none")]
    verified_file_count: Option<u8>,
    next_actor: Actor,
    next_action: Action,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    budget: Budget,
    terminal: bool,
}

fn identifier(value: &str) -> bool {
    (1..=80).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

fn canonical_uuid(value: &str) -> bool {
    value.len() == 36
        && Uuid::parse_str(value).is_ok_and(|id| {
            id.get_variant() == uuid::Variant::RFC4122
                && id.get_version() == Some(uuid::Version::Random)
                && id.to_string() == value
        })
}

fn positive(value: u64) -> bool {
    (1..=MAX_SAFE_INTEGER).contains(&value)
}

impl Projection {
    #[cfg(unix)]
    pub(crate) fn recovery_identity(&self) -> (&str, &str, u64, Option<u64>) {
        (&self.session_id, &self.goal_id, self.goal_revision, self.observed_at_ms)
    }

    fn parse(value: &Value) -> Option<Self> {
        // The typed envelope has fewer than 32 fields and 2 KiB of payload.
        let fields = value.as_object()?;
        if fields.len() > 32
            || fields.values().any(Value::is_null)
            || value.to_string().len() > 2048
        {
            return None;
        }
        let projection = Self::deserialize(value).ok()?;
        projection.valid().then_some(projection)
    }

    fn valid(&self) -> bool {
        let number = self.issue_key.rsplit_once('-');
        let valid_issue = number.is_some_and(|(project, number)| {
            project == self.project
                && (1..=18).contains(&number.len())
                && number.bytes().all(|byte| byte.is_ascii_digit())
        });
        self.version == 1
            && positive(self.ordinal)
            && self.goal_revision <= MAX_SAFE_INTEGER
            && [&self.session_id, &self.run_id, &self.goal_id]
                .into_iter()
                .all(|id| canonical_uuid(id))
            && identifier(&self.worker)
            && identifier(&self.project)
            && valid_issue
            && self.valid_observation()
            && self.valid_decision()
            && self.budget.deadline_ms <= MAX_SAFE_INTEGER
            && self.budget.requests_reserved <= self.budget.max_requests
            && self.budget.tools_reserved <= self.budget.max_tools
    }

    fn valid_observation(&self) -> bool {
        if self.observation == Observation::Unavailable {
            return self.observed_at_ms.is_none()
                && self.issue_revision.is_none()
                && self.submission_id.is_none()
                && self.submission_revision.is_none()
                && self.review.is_none()
                && self.reviewer.is_none();
        }
        self.observed_at_ms.is_some_and(positive)
            && self.issue_revision.is_some_and(positive)
            && self.submission_id.as_deref().is_none_or(canonical_uuid)
            && self.submission_revision.is_none_or(|revision| {
                self.submission_id.is_some()
                    && positive(revision)
                    && Some(revision) <= self.issue_revision
            })
            && (self.review.is_none() || self.submission_id.is_some())
            && self.reviewer.as_deref().is_none_or(|reviewer| {
                identifier(reviewer)
                    && reviewer != self.worker
                    && matches!(
                        self.review,
                        Some(Review::Approved | Review::ChangesRequested)
                    )
            })
    }

    fn valid_decision(&self) -> bool {
        if self.disposition == Disposition::Verified
            || self.reason == Some(Reason::GoalVerified)
            || self.artifact == Artifact::Verified
        {
            return self.valid_completion();
        }
        let action_matches_actor = match self.next_action {
            Action::Work | Action::CorrectSubmission => self.next_actor == Actor::Worker,
            Action::ReviewSubmission | Action::CloseIssue => {
                self.next_actor == Actor::IndependentReviewer
            }
            Action::InspectPermissions
            | Action::ReviewChangedArtifact
            | Action::ReconcileEffects
            | Action::InspectWorkboard
            | Action::InspectVerifier => self.next_actor == Actor::Operator,
            Action::None => self.next_actor == Actor::None,
        };
        action_matches_actor
            && self.verified_file_count.is_none()
            && (self.artifact != Artifact::Changed
                || self.reason == Some(Reason::GoalArtifactChanged))
            && (self.reason != Some(Reason::GoalPermissionRequired)
                || (self.disposition == Disposition::Blocked
                    && self.next_action == Action::InspectPermissions))
            && (self.next_action != Action::CloseIssue || self.review == Some(Review::Approved))
            && (self.next_action != Action::ReviewSubmission
                || matches!(self.review, None | Some(Review::Pending)))
            && (self.next_action != Action::CorrectSubmission
                || self.review == Some(Review::ChangesRequested))
    }

    fn valid_completion(&self) -> bool {
        if !self.terminal
            || self.disposition != Disposition::Verified
            || self.reason != Some(Reason::GoalVerified)
            || self.observation != Observation::Current
            || self.next_actor != Actor::None
            || self.next_action != Action::None
        {
            return false;
        }
        match self.artifact {
            Artifact::Verified => {
                self.review == Some(Review::Approved)
                    && matches!((self.submission_revision, self.issue_revision),
                        (Some(submission), Some(issue)) if submission < issue)
                    && self
                        .verified_file_count
                        .is_some_and(|count| (1..=32).contains(&count))
            }
            // Harness may confirm an independently reviewed issue outside
            // foreground review without disclosing another worker's submission.
            Artifact::NotConfigured => {
                self.verified_file_count.is_none()
                    && matches!(self.review, None | Some(Review::Approved))
            }
            _ => false,
        }
    }

    fn same_run(&self, next: &Self) -> bool {
        self.run_id == next.run_id
            && self.goal_id == next.goal_id
            && self.worker == next.worker
            && self.project == next.project
            && self.issue_key == next.issue_key
    }

    pub(crate) fn after_turn(mut self) -> Self {
        if !self.terminal && self.observation == Observation::Current {
            self.observation = Observation::Historical;
        }
        self
    }

    pub(crate) fn browser_view(&self, origin: Option<&url::Url>) -> Value {
        let mut view = json!(self);
        if let Some(origin) = origin {
            let mut link = origin.clone();
            let mut query = link.query_pairs_mut();
            query
                .append_pair("project", &self.project)
                .append_pair("issue", &self.issue_key);
            if let Some(submission) = &self.submission_id {
                query.append_pair("submission", submission);
            }
            drop(query);
            view["workboardUrl"] = Value::String(link.into());
        }
        view
    }
}

#[derive(PartialEq, Eq)]
struct IssueEvidence {
    revision: u64,
    submission_id: Option<String>,
    submission_revision: Option<u64>,
    review: Option<Review>,
    reviewer: Option<String>,
}

impl IssueEvidence {
    fn from_view(view: &Projection) -> Option<Self> {
        Some(Self {
            revision: view.issue_revision?,
            submission_id: view.submission_id.clone(),
            submission_revision: view.submission_revision,
            review: view.review,
            reviewer: view.reviewer.clone(),
        })
    }

    fn admits(&self, next: &Self) -> bool {
        next.revision > self.revision || self == next
    }
}

#[derive(Default)]
struct Updates {
    latest: Option<Projection>,
    issue: Option<IssueEvidence>,
    #[cfg(unix)]
    recovery: Option<crate::workspace::recovery::Binding>,
}

/// One owned Workspace turn and its one ACP dispatch share this latest value.
#[derive(Clone, Default)]
pub(crate) struct Status(Arc<Mutex<Updates>>);

impl Status {
    pub(crate) fn latest(&self) -> Option<Projection> {
        self.0.lock().unwrap().latest.clone()
    }

    #[cfg(unix)]
    pub(crate) fn bind_recovery(&self, binding: crate::workspace::recovery::Binding) {
        self.0.lock().unwrap().recovery = Some(binding);
    }

    #[cfg(unix)]
    pub(crate) fn recovery(&self) -> Option<crate::workspace::recovery::Binding> {
        let updates = self.0.lock().unwrap();
        let binding = updates.recovery.as_ref()?;
        (updates.latest.as_ref()?.session_id == binding.entry.session_id).then(|| binding.clone())
    }
}

pub(crate) struct Active {
    pub(crate) session: String,
    pub(crate) status: Status,
}

impl Active {
    pub(crate) fn accept(&self, value: &Value, from_reply: bool) {
        let Some(next) = Projection::parse(value) else {
            return;
        };
        if next.session_id != self.session || (from_reply && !next.terminal) {
            return;
        }
        let mut updates = self.status.0.lock().unwrap();
        if let Some(previous) = updates.latest.as_ref()
            && (!previous.same_run(&next)
                || previous.terminal
                || next.ordinal <= previous.ordinal
                || next.goal_revision < previous.goal_revision)
        {
            return;
        }
        if let Some(issue) = IssueEvidence::from_view(&next) {
            if updates
                .issue
                .as_ref()
                .is_some_and(|previous| !previous.admits(&issue))
            {
                return;
            }
            // Unavailable evidence can change the visible status but must
            // not reset the admitted Workboard revision for this prompt.
            updates.issue = Some(issue);
        }
        updates.latest = Some(next);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn waiting() -> Value {
        json!({
            "version": 1,
            "sessionId": "8710ac6d-746d-405c-8ad9-a410708a19bf",
            "runId": "d094b264-220d-4b9f-8bd0-26c839c4d33f",
            "goalId": "7e9c98f1-eff0-4ce2-b1b5-a16219e19249",
            "ordinal": 2,
            "goalRevision": 1,
            "disposition": "waiting",
            "worker": "worker",
            "project": "QA",
            "issueKey": "QA-1",
            "observation": "current",
            "observedAtMs": 1797655200000_u64,
            "issueRevision": 4,
            "submissionId": "8ef7d5c2-106c-45a2-ad11-3ff57f92c60e",
            "submissionRevision": 4,
            "review": "pending",
            "artifact": "pending",
            "nextActor": "independent_reviewer",
            "nextAction": "review_submission",
            "reason": "goal_awaiting_review",
            "budget": {
                "deadlineMs": 1797655350000_u64,
                "requestsReserved": 11,
                "maxRequests": 24,
                "toolsReserved": 14,
                "maxTools": 28
            },
            "terminal": false
        })
    }

    pub(crate) fn denied() -> Value {
        let mut value = waiting();
        for field in [
            "observedAtMs",
            "issueRevision",
            "submissionId",
            "submissionRevision",
            "review",
        ] {
            value.as_object_mut().unwrap().remove(field);
        }
        value["ordinal"] = 3.into();
        value["disposition"] = "blocked".into();
        value["observation"] = "unavailable".into();
        value["nextActor"] = "operator".into();
        value["nextAction"] = "inspect_permissions".into();
        value["reason"] = "goal_permission_required".into();
        value["terminal"] = true.into();
        value
    }

    pub(crate) fn verified() -> Value {
        let mut value = waiting();
        value["ordinal"] = 5.into();
        value["goalRevision"] = 4.into();
        value["issueRevision"] = 10.into();
        value["submissionRevision"] = 8.into();
        value["review"] = "approved".into();
        value["reviewer"] = "reviewer".into();
        value["disposition"] = "verified".into();
        value["artifact"] = "verified".into();
        value["verifiedFileCount"] = 1.into();
        value["nextActor"] = "none".into();
        value["nextAction"] = "none".into();
        value["reason"] = "goal_verified".into();
        value["terminal"] = true.into();
        value
    }

    #[test]
    fn typed_projection_rejects_unbound_or_inconsistent_evidence() {
        let view = waiting();
        for (field, bad) in [
            ("version", json!(1.0)),
            ("ordinal", json!(0)),
            ("goalRevision", json!(MAX_SAFE_INTEGER + 1)),
            ("runId", json!("D094B264-220D-4B9F-8BD0-26C839C4D33F")),
            ("goalId", json!("7e9c98f1-eff0-1ce2-b1b5-a16219e19249")),
            ("project", json!("other")),
            ("issueKey", json!("QA-")),
            ("observedAtMs", json!(null)),
            ("submissionRevision", json!(5)),
            ("reviewer", json!("worker")),
            ("artifact", json!("verified")),
            ("verifiedFileCount", json!(1)),
            ("reason", json!("arbitrary model text")),
            ("nextActor", json!("worker")),
            ("nextAction", json!("close_issue")),
            ("workboardUrl", json!("https://untrusted.example")),
        ] {
            let mut invalid = view.clone();
            invalid[field] = bad;
            assert!(Projection::parse(&invalid).is_none(), "{field}");
        }
        let mut invalid = denied();
        invalid["submissionId"] = view["submissionId"].clone();
        assert!(Projection::parse(&invalid).is_none());
        assert!(Projection::parse(&denied()).is_some());
        assert!(Projection::parse(&verified()).is_some());
    }

    #[test]
    fn completion_requires_matching_current_terminal_evidence() {
        let proof = verified();
        for (field, value) in [
            ("terminal", json!(false)),
            ("disposition", json!("waiting")),
            ("reason", json!("goal_awaiting_review")),
            ("observation", json!("historical")),
            ("nextActor", json!("operator")),
            ("nextAction", json!("inspect_workboard")),
            ("artifact", json!("pending")),
            ("review", json!("changes_requested")),
            ("submissionRevision", proof["issueRevision"].clone()),
            ("verifiedFileCount", json!(0)),
            ("verifiedFileCount", json!(33)),
        ] {
            let mut invalid = proof.clone();
            invalid[field] = value;
            assert!(Projection::parse(&invalid).is_none(), "{field}");
        }
        for field in [
            "reason",
            "submissionRevision",
            "review",
            "verifiedFileCount",
        ] {
            let mut invalid = proof.clone();
            invalid.as_object_mut().unwrap().remove(field);
            assert!(Projection::parse(&invalid).is_none(), "{field}");
        }

        let mut incomplete = denied();
        incomplete["disposition"] = "verified".into();
        incomplete["nextActor"] = "none".into();
        incomplete["nextAction"] = "none".into();
        incomplete.as_object_mut().unwrap().remove("reason");
        assert!(Projection::parse(&incomplete).is_none());
    }

    #[test]
    fn no_file_completion_preserves_owned_or_issue_only_evidence() {
        let mut value = verified();
        value["artifact"] = "not_configured".into();
        value.as_object_mut().unwrap().remove("verifiedFileCount");
        let origin = url::Url::parse("https://board.example").unwrap();
        let owned = Projection::parse(&value)
            .unwrap()
            .browser_view(Some(&origin));
        assert!(
            owned["workboardUrl"]
                .as_str()
                .unwrap()
                .contains("&submission=")
        );
        assert_eq!(owned["review"], "approved");

        // Older Workboard evidence may omit the revision and reviewer name.
        for field in ["submissionRevision", "reviewer"] {
            value.as_object_mut().unwrap().remove(field);
        }
        assert!(Projection::parse(&value).is_some());
        value.as_object_mut().unwrap().remove("review");
        assert!(
            Projection::parse(&value).is_some(),
            "partial display evidence"
        );
        value["review"] = "pending".into();
        assert!(Projection::parse(&value).is_none(), "contradictory review");
        value.as_object_mut().unwrap().remove("review");

        value.as_object_mut().unwrap().remove("submissionId");
        let issue_only = Projection::parse(&value)
            .unwrap()
            .browser_view(Some(&origin));
        assert_eq!(
            issue_only["workboardUrl"],
            "https://board.example/?project=QA&issue=QA-1"
        );
        for field in [
            "submissionId",
            "submissionRevision",
            "review",
            "reviewer",
            "verifiedFileCount",
        ] {
            assert!(issue_only.get(field).is_none(), "{field}");
        }
        value["observation"] = "historical".into();
        assert!(
            Projection::parse(&value).is_none(),
            "no current Workboard completion"
        );
    }

    #[test]
    fn inconsistent_workboard_evidence_cannot_consume_a_later_ordinal() {
        let mut waiting = waiting();
        waiting["issueRevision"] = 7.into();
        waiting["submissionRevision"] = 7.into();
        let active = Active {
            session: waiting["sessionId"].as_str().unwrap().into(),
            status: Status::default(),
        };
        active.accept(&waiting, false);
        let starting = active.status.latest().unwrap();
        let mut older = waiting.clone();
        older["ordinal"] = 90.into();
        older["issueRevision"] = 4.into();
        older["submissionRevision"] = 4.into();
        older["submissionId"] = "fcf81571-0051-4983-a8b5-a0686cc4bd78".into();
        active.accept(&older, false);
        for (field, value) in [
            ("submissionId", older["submissionId"].clone()),
            ("submissionRevision", json!(6)),
        ] {
            let mut conflict = waiting.clone();
            conflict["ordinal"] = 91.into();
            conflict[field] = value;
            active.accept(&conflict, false);
        }
        assert_eq!(starting, active.status.latest().unwrap());

        let mut approval = waiting.clone();
        approval["ordinal"] = 92.into();
        approval["review"] = "approved".into();
        approval["reviewer"] = "reviewer".into();
        approval["nextAction"] = "close_issue".into();
        active.accept(&approval, false);
        assert_eq!(
            starting,
            active.status.latest().unwrap(),
            "same revision changes verdict"
        );

        approval["ordinal"] = 3.into();
        approval["issueRevision"] = 8.into();
        active.accept(&approval, false);
        assert_eq!(
            active.status.latest().unwrap().review,
            Some(Review::Approved)
        );
        let mut conflict = approval.clone();
        conflict["ordinal"] = 93.into();
        conflict["reviewer"] = "different-reviewer".into();
        active.accept(&conflict, false);
        assert_eq!(
            active.status.latest().unwrap().reviewer.as_deref(),
            Some("reviewer")
        );

        let mut terminal = verified();
        terminal["ordinal"] = 4.into();
        terminal["goalRevision"] = waiting["goalRevision"].clone();
        terminal["issueRevision"] = 9.into();
        terminal["submissionRevision"] = approval["submissionRevision"].clone();
        active.accept(&terminal, true);
        let final_view = active.status.latest().unwrap();
        assert_eq!(final_view.ordinal, 4);
        assert_eq!(final_view.goal_revision, starting.goal_revision);
        assert_eq!(final_view.artifact, Artifact::Verified);
    }

    #[test]
    fn observation_can_be_lost_or_restored_without_forgetting_issue_order() {
        let initial = waiting();
        let active = Active {
            session: initial["sessionId"].as_str().unwrap().into(),
            status: Status::default(),
        };
        active.accept(&initial, false);
        let mut historical = initial.clone();
        historical["ordinal"] = 3.into();
        historical["observation"] = "historical".into();
        active.accept(&historical, false);
        assert_eq!(
            active.status.latest().unwrap().observation,
            Observation::Historical
        );

        let mut unavailable = denied();
        unavailable["ordinal"] = 4.into();
        unavailable["terminal"] = false.into();
        active.accept(&unavailable, false);
        assert_eq!(
            active.status.latest().unwrap().observation,
            Observation::Unavailable
        );

        let mut older = initial.clone();
        older["ordinal"] = 100.into();
        older["issueRevision"] = 3.into();
        older["submissionRevision"] = 3.into();
        active.accept(&older, false);
        assert_eq!(active.status.latest().unwrap().ordinal, 4);

        let mut fresh = initial.clone();
        fresh["ordinal"] = 5.into();
        fresh["observedAtMs"] = 1797655202000_u64.into();
        active.accept(&fresh, false);
        assert_eq!(
            active.status.latest().unwrap().observation,
            Observation::Current
        );

        // A newer Workboard revision can replace the exact submission.
        fresh["ordinal"] = 6.into();
        fresh["issueRevision"] = 7.into();
        fresh["submissionRevision"] = 7.into();
        fresh["submissionId"] = "fcf81571-0051-4983-a8b5-a0686cc4bd78".into();
        active.accept(&fresh, false);
        assert_eq!(
            active.status.latest().unwrap().submission_id.as_deref(),
            fresh["submissionId"].as_str()
        );

        for mut stop in [fresh, unavailable] {
            stop["ordinal"] = 7.into();
            stop["disposition"] = "cancelled".into();
            stop["reason"] = "goal_cancelled".into();
            stop["nextActor"] = "operator".into();
            stop["nextAction"] = "inspect_verifier".into();
            stop["terminal"] = true.into();
            if stop["observation"] == "current" {
                stop["observation"] = "historical".into();
            }
            let next_prompt = Active {
                session: active.session.clone(),
                status: Status::default(),
            };
            next_prompt.accept(&initial, false);
            next_prompt.accept(&stop, true);
            let stopped = next_prompt.status.latest().unwrap();
            assert!(stopped.terminal);
            assert_eq!(stopped.disposition, Disposition::Cancelled);
        }
    }

    #[test]
    fn turn_scope_accepts_forward_progress_and_freezes_terminal_state() {
        let start = waiting();
        let status = Status::default();
        let active = Active {
            session: start["sessionId"].as_str().unwrap().into(),
            status,
        };
        active.accept(&start, true);
        assert!(
            active.status.latest().is_none(),
            "nonterminal reply metadata"
        );
        let mut wrong = start.clone();
        wrong["sessionId"] = "fcf81571-0051-4983-a8b5-a0686cc4bd78".into();
        active.accept(&wrong, false);
        assert!(active.status.latest().is_none());
        active.accept(&start, false);
        let observed = active.status.latest().unwrap();
        active.accept(&start, false);
        let mut conflict = start.clone();
        conflict["observedAtMs"] = 5.into();
        active.accept(&conflict, false);
        assert_eq!(active.status.latest().unwrap(), observed);
        let mut foreign_run = verified();
        foreign_run["runId"] = "fcf81571-0051-4983-a8b5-a0686cc4bd78".into();
        active.accept(&foreign_run, true);
        assert_eq!(active.status.latest().unwrap(), observed);
        assert_eq!(
            observed.clone().after_turn().observation,
            Observation::Historical
        );
        active.accept(&verified(), true);
        active.accept(&start, false);
        let mut later = verified();
        later["ordinal"] = 6.into();
        later["goalRevision"] = 5.into();
        active.accept(&later, true);
        let accepted = active.status.latest().unwrap();
        assert_eq!(accepted.ordinal, 5);
        let origin = url::Url::parse("https://board.example").unwrap();
        let browser = accepted.browser_view(Some(&origin));
        assert_eq!(browser["goalRevision"], 4);
        assert_eq!(browser["issueRevision"], 10);
        assert_eq!(browser["submissionRevision"], 8);
        for hidden in ["version", "ordinal", "runId", "sessionId"] {
            assert!(browser.get(hidden).is_none());
        }
        assert_eq!(
            browser["workboardUrl"],
            "https://board.example/?project=QA&issue=QA-1&submission=8ef7d5c2-106c-45a2-ad11-3ff57f92c60e"
        );
    }
}
