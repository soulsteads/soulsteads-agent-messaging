//! Explicit inspection of a local Harness journal. This never opens an ACP session.

use crate::{goal_status::Projection, store::Entry};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

const MAX_OUTPUT: u64 = 4096;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocalHarness {
    executable: PinnedPath,
    configuration: PinnedPath,
    home: PinnedPath,
    cwd: PinnedPath,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PinnedPath {
    path: PathBuf,
    identity: Identity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    device: u64,
    inode: u64,
    uid: u32,
    mode: u32,
    file_version: Option<(u64, i64, i64, i64, i64)>,
}

impl PinnedPath {
    fn new(path: &str, file: bool) -> Option<Self> {
        let path = PathBuf::from(path);
        if !path.is_absolute() || fs::canonicalize(&path).ok()?.as_os_str() != path.as_os_str() {
            return None;
        }
        let meta = fs::metadata(&path).ok()?;
        // Use the same ancestry rules as the Workspace state directory.
        // SAFETY: geteuid takes no arguments and does not change process state.
        let service_uid = unsafe { libc::geteuid() };
        if (file && !meta.is_file())
            || (!file && !meta.is_dir())
            || meta.mode() & 0o022 != 0
            || ![0, service_uid].contains(&meta.uid())
            || super::validate_private_ancestry(&path).is_err()
        {
            return None;
        }
        Some(Self {
            path,
            identity: Identity {
                device: meta.dev(),
                inode: meta.ino(),
                uid: meta.uid(),
                mode: meta.mode(),
                // The directory contents may be updated by legitimate owner
                // activity. A replaced directory is still a different identity.
                file_version: file.then(|| {
                    (
                        meta.len(),
                        meta.mtime(),
                        meta.mtime_nsec(),
                        meta.ctime(),
                        meta.ctime_nsec(),
                    )
                }),
            },
        })
    }

    fn still_pinned(&self) -> bool {
        Self::new(
            self.path.to_str().unwrap_or_default(),
            self.identity.file_version.is_some(),
        )
        .as_ref()
            == Some(self)
    }
}

impl LocalHarness {
    pub(crate) fn from_backend(backend: &Value) -> Option<Self> {
        let command = backend["command"].as_str()?;
        let [config_flag, config, home_flag, home, subcommand] =
            backend["args"].as_array()?.as_slice()
        else {
            return None;
        };
        if config_flag != "--config"
            || home_flag != "--home"
            || subcommand != "acp"
            || Path::new(command).file_name()?.to_str()? != "soulsteads-harness"
        {
            return None;
        }
        let executable = PinnedPath::new(command, true)?;
        let configuration = PinnedPath::new(config.as_str()?, true)?;
        let home = PinnedPath::new(home.as_str()?, false)?;
        let cwd = PinnedPath::new(backend["agentHome"].as_str()?, false)?;
        if [&executable, &configuration, &home]
            .into_iter()
            .any(|entry| entry.path.starts_with(&cwd.path))
            || executable.identity.mode & 0o111 == 0
        {
            return None;
        }
        // An explicitly trusted native installation is required. Do not accept
        // shell wrappers even when renamed to match the executable's basename.
        let mut prefix = [0; 4];
        File::open(&executable.path)
            .ok()?
            .read_exact(&mut prefix)
            .ok()?;
        if !matches!(
            &prefix,
            b"\x7fELF"
                | b"\xcf\xfa\xed\xfe"
                | b"\xfe\xed\xfa\xcf"
                | b"\xca\xfe\xba\xbe"
                | b"\xca\xfe\xba\xbf"
        ) {
            return None;
        }
        Some(Self {
            executable,
            configuration,
            home,
            cwd,
        })
    }

    pub(crate) fn matches_cwd(&self, cwd: &str) -> bool {
        self.cwd.path.as_os_str() == cwd
    }

    fn still_pinned(&self) -> bool {
        [&self.executable, &self.configuration, &self.home, &self.cwd]
            .into_iter()
            .all(PinnedPath::still_pinned)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Binding {
    pub(crate) entry: Entry,
    pub(crate) harness: LocalHarness,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Disposition {
    Runnable,
    Waiting,
    Blocked,
    Cancelled,
    Verified,
}

#[derive(Deserialize)]
struct Snapshot {
    #[serde(rename = "type")]
    kind: String,
    version: u8,
    session_id: String,
    goal_id: String,
    disposition: Disposition,
    revision: u64,
    #[serde(rename = "last_readback_at_ms")]
    last_evidence_record_at_ms: Option<u64>,
    reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum State {
    RecordedVerification,
    Blocked,
    NeedsReconciliation,
    Historical,
    Cancelled,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Outcome {
    state: State,
    goal_revision: u64,
    last_evidence_record_at_ms: Option<u64>,
}

impl Snapshot {
    fn outcome(self, projection: &Projection, session: &str, now_ms: u64) -> Option<Outcome> {
        let (original_session, goal, original_revision, original_readback) =
            projection.recovery_identity();
        if self.kind != "durable_goal_status"
            || self.version != 1
            || self.session_id != session
            || self.session_id != original_session
            || self.goal_id != goal
            || self.revision < original_revision
            || self.revision > MAX_SAFE_INTEGER
            || self
                .last_evidence_record_at_ms
                .is_some_and(|at| at == 0 || at > now_ms)
        {
            return None;
        }
        let advanced = self.revision > original_revision;
        let reason = self
            .reason
            .as_deref()
            .map(|reason| reason.split_once(':').map_or(reason, |(code, _)| code));
        let state = match (self.disposition, reason) {
            (Disposition::Verified, Some("goal_verified"))
                if advanced
                    && self.last_evidence_record_at_ms.is_some_and(|at| {
                        original_readback.is_none_or(|original| at > original)
                    }) =>
            {
                State::RecordedVerification
            }
            (Disposition::Verified, _) => return None,
            (
                _,
                Some(
                    "goal_review_authority_lost"
                    | "goal_evidence_unavailable"
                    | "goal_artifact_evidence_unavailable"
                    | "goal_evidence_stale"
                    | "goal_wrong_identity"
                    | "goal_unknown_effect"
                    | "goal_initial_dispatch_unconfirmed"
                    | "goal_correction_dispatch_unconfirmed"
                    | "goal_uncertain",
                ),
            ) => State::NeedsReconciliation,
            (Disposition::Blocked, _) if advanced => State::Blocked,
            (Disposition::Cancelled, _) if advanced => State::Cancelled,
            _ => State::Historical,
        };
        Some(Outcome {
            state,
            goal_revision: self.revision,
            last_evidence_record_at_ms: self.last_evidence_record_at_ms,
        })
    }
}

pub(super) async fn inspect(binding: &Binding, projection: &Projection) -> Option<Outcome> {
    let harness = &binding.harness;
    let session = &binding.entry.session_id;
    if projection.recovery_identity().0 != session || !harness.still_pinned() {
        return None;
    }
    let mut child = Command::new(&harness.executable.path)
        .arg("--config")
        .arg(&harness.configuration.path)
        .arg("--home")
        .arg(&harness.home.path)
        .args(["goal-status", session, "--format", "json"])
        .current_dir(&harness.cwd.path)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut output = Vec::new();
    let mut stdout = child.stdout.take()?.take(MAX_OUTPUT + 1);
    let result = timeout(Duration::from_secs(3), async {
        stdout.read_to_end(&mut output).await.ok()?;
        if output.len() as u64 > MAX_OUTPUT {
            return None;
        }
        child.wait().await.ok()?.success().then_some(())
    })
    .await;
    if !matches!(result, Ok(Some(()))) {
        let _ = child.kill().await;
        return None;
    }
    if !harness.still_pinned() {
        return None;
    }
    let now = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()?;
    serde_json::from_slice::<Snapshot>(&output)
        .ok()?
        .outcome(projection, session, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goal_status::{Active, Status, tests::waiting};
    use serde_json::json;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn original() -> Projection {
        let view = waiting();
        let status = Status::default();
        Active {
            session: view["sessionId"].as_str().unwrap().to_owned(),
            status: status.clone(),
        }
        .accept(&view, false);
        status.latest().unwrap()
    }

    fn snapshot(view: &Projection) -> Snapshot {
        let (session, goal, revision, at) = view.recovery_identity();
        serde_json::from_value(json!({
            "type": "durable_goal_status", "version": 1, "session_id": session,
            "goal_id": goal, "revision": revision + 1,
            "disposition": "verified", "reason": "goal_verified", "last_readback_at_ms": at.unwrap() + 1
        }))
        .unwrap()
    }

    #[test]
    fn accepts_only_an_exact_advanced_verification_with_an_evidence_record() {
        let view = original();
        let (session, _, revision, readback) = view.recovery_identity();
        let now = readback.unwrap() + 5;
        let outcome = snapshot(&view).outcome(&view, session, now).unwrap();
        assert_eq!(outcome.state, State::RecordedVerification);
        assert_eq!(outcome.goal_revision, revision + 1);
        assert_eq!(outcome.last_evidence_record_at_ms, Some(now - 4));

        for invalidate in [
            |row: &mut Snapshot| row.kind = "another_status".into(),
            |row: &mut Snapshot| row.version += 1,
            |row: &mut Snapshot| row.session_id = uuid::Uuid::new_v4().to_string(),
            |row: &mut Snapshot| row.goal_id = uuid::Uuid::new_v4().to_string(),
            |row: &mut Snapshot| row.revision -= 1,
            |row: &mut Snapshot| row.last_evidence_record_at_ms = None,
            |row: &mut Snapshot| row.last_evidence_record_at_ms = Some(u64::MAX),
            |row: &mut Snapshot| row.reason = None,
        ] {
            let mut row = snapshot(&view);
            invalidate(&mut row);
            assert!(row.outcome(&view, session, now).is_none());
        }
    }

    #[test]
    fn distinguishes_historical_progress_from_a_recorded_block() {
        let view = original();
        let (session, _, revision, readback) = view.recovery_identity();
        let now = readback.unwrap() + 5;

        let mut row = snapshot(&view);
        row.revision = revision;
        row.disposition = Disposition::Waiting;
        row.reason = Some("goal_awaiting_review".into());
        assert_eq!(
            row.outcome(&view, session, now).unwrap().state,
            State::Historical
        );

        let mut row = snapshot(&view);
        row.disposition = Disposition::Blocked;
        row.reason = Some("goal_artifact_changed".into());
        assert_eq!(
            row.outcome(&view, session, now).unwrap().state,
            State::Blocked
        );

        let mut row = snapshot(&view);
        row.disposition = Disposition::Blocked;
        row.reason = Some("goal_review_authority_lost".into());
        assert_eq!(
            row.outcome(&view, session, now).unwrap().state,
            State::NeedsReconciliation
        );
    }

    #[test]
    fn evidence_record_clock_and_known_reason_do_not_claim_a_fresh_observation() {
        let view = original();
        let (session, _, _, observation) = view.recovery_identity();
        let mut row = snapshot(&view);
        row.disposition = Disposition::Blocked;
        row.reason = Some("goal_evidence_unavailable: PRIVATE diagnostic".into());
        let now = observation.unwrap() + 5;
        assert_eq!(
            serde_json::to_value(row.outcome(&view, session, now).unwrap()).unwrap(),
            json!({
                "state": "needs_reconciliation",
                "goalRevision": view.recovery_identity().2 + 1,
                "lastEvidenceRecordAtMs": observation.unwrap() + 1
            })
        );

        let mut row = snapshot(&view);
        row.disposition = Disposition::Blocked;
        row.reason = Some("goal_evidence_unavailable_unknown: PRIVATE diagnostic".into());
        assert_eq!(
            row.outcome(&view, session, now).unwrap().state,
            State::Blocked
        );

        let mut row = snapshot(&view);
        row.reason = Some("goal_evidence_unavailable: PRIVATE diagnostic".into());
        assert!(row.outcome(&view, session, now).is_none());
    }

    #[test]
    fn requires_direct_native_paths_and_detects_replaced_inputs() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let exe = root.join("soulsteads-harness");
        let workspace = root.join("workspace");
        let home = root.join("state");
        let config = root.join("agent.toml");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&home).unwrap();
        fs::write(&exe, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&config, "original").unwrap();
        let mut backend = json!({
            "command": exe,
            "args": ["--config", config, "--home", home, "acp"],
            "agentHome": workspace,
        });
        assert!(LocalHarness::from_backend(&backend).is_none());
        fs::write(&exe, b"\x7fELF").unwrap();
        let pinned = LocalHarness::from_backend(&backend).unwrap();
        assert!(pinned.still_pinned());

        let alias = root.join("alias");
        symlink(&home, &alias).unwrap();
        backend["args"][3] = json!(alias);
        assert!(LocalHarness::from_backend(&backend).is_none());
        backend["args"][3] = json!(home);
        backend["args"][4] = json!("run");
        assert!(LocalHarness::from_backend(&backend).is_none());

        fs::write(&config, "changed after opening the session").unwrap();
        assert!(!pinned.still_pinned());
    }
}
