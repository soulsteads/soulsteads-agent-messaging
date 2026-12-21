//! Trusted local operator configuration for the reviewed Home launcher.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};
use uuid::Uuid;

static PREVIEWS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

pub(crate) const LINKED: &str = "codex-home-linked";
pub(crate) const DETACHED: &str = "codex-home-detached";
pub(crate) const LAUNCH_ENV: &str = "SOULSTEADS_REVIEWED_HOME_LAUNCH";
pub(crate) const UNAVAILABLE: &str = "Home preview is unavailable. Check the local Home installation, approved profile and Codex sign-in, then preview again.";
pub(crate) const REAPPROVE: &str = "Home approval no longer matches. If Home can verify the original approval, reconnect with it. Otherwise keep this chat and configure a separate linked agent for the new approval.";
pub(crate) const DIFFERENT_APPROVAL: &str = "This chat is bound to a different Home approval. Keep its conversation and native history, then configure a separate linked agent with dedicated Codex state for the new approval.";
pub(crate) const BINDING: &str = "Workspace cannot verify this chat's saved binding. Restore the original Messaging binding and matching native Codex history from backup.";
pub(crate) const BINDING_PUBLICATION: &str = "Workspace could not confirm the native binding. The message was not sent. Refresh and check the saved binding before sending again.";
pub(crate) const REVIEW_LEGACY: &str = "Review and reconnect this upgraded Home link before sending. The original conversation and native history are preserved.";
pub(crate) const HISTORY: &str = "The saved Codex thread could not be verified. If you have its matching native history, restore it before sending again. If no backup exists, keep this transcript and set up a separate linked agent.";
pub(crate) const NEW_THREAD: &str = "Codex could not prepare a saved thread. The message was not sent. Check the approved Codex setup, then send a new message.";

#[derive(Clone, Copy, Debug)]
pub(crate) enum LinkFailure {
    Detached,
    Unavailable,
    Approval,
    Binding,
    BindingPublication,
    History,
    NewThread,
    UpgradeReview,
}

impl LinkFailure {
    pub(crate) fn guidance(&self) -> &'static str {
        match self {
            Self::Detached => {
                "Preview and link the approved Home profile before sending a message."
            }
            Self::Unavailable => UNAVAILABLE,
            Self::Approval => REAPPROVE,
            Self::Binding => BINDING,
            Self::BindingPublication => BINDING_PUBLICATION,
            Self::History => HISTORY,
            Self::NewThread => NEW_THREAD,
            Self::UpgradeReview => REVIEW_LEGACY,
        }
    }
}

impl std::fmt::Display for LinkFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.guidance())
    }
}

impl std::error::Error for LinkFailure {}

/// Private Workspace SQLite owns this record together with the chat revision.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WorkspaceHomeLink {
    pub(crate) approval: Option<String>,
    pub(crate) state: HomeState,
    pub(crate) binding: HomeBinding,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum HomeState {
    Active,
    Detached,
    UpgradeReview,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub(crate) enum HomeBinding {
    Pending,
    Missing,
    Native { thread: Uuid, workspace: PathBuf },
}

impl WorkspaceHomeLink {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.approval.as_deref().is_none_or(valid_binding_identity),
            "Invalid Workspace Home approval"
        );
        ensure!(
            self.approval.is_some()
                || (self.state != HomeState::Active && self.binding == HomeBinding::Missing),
            "Missing Workspace Home approval"
        );
        ensure!(
            self.state != HomeState::Active || self.binding != HomeBinding::Missing,
            "Active Workspace Home link has no verified binding"
        );
        if let HomeBinding::Native { thread, workspace } = &self.binding {
            ensure!(
                !thread.is_nil()
                    && workspace.is_absolute()
                    && workspace.to_str().is_some_and(|value| {
                        value.len() <= 4096 && !value.chars().any(char::is_control)
                    }),
                "Invalid Workspace Home native binding"
            );
        }
        Ok(())
    }
}

pub(crate) fn valid_binding_identity(value: &str) -> bool {
    value.strip_prefix("home-codex-sha256:").is_some_and(digest)
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HomeLink {
    pub(crate) owner: String,
    pub(crate) codex_home: PathBuf,
    label: String,
    account_label: String,
    executable: PathBuf,
    name: String,
    source: PathBuf,
    profile: String,
    model: String,
    review_id: String,
    restriction: Option<String>,
    additional_write_root: Option<PathBuf>,
    #[serde(default)]
    include_memory: bool,
    mcp_config: Option<PathBuf>,
    #[serde(default)]
    deny_read: Vec<PathBuf>,
    #[serde(default)]
    use_https_proxy: bool,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ApprovedLaunch {
    executable: PathBuf,
    args: Vec<String>,
    pub(crate) workspace: PathBuf,
    pub(crate) model: String,
    pub(crate) policy: String,
}

pub(crate) struct Preview {
    pub(crate) view: Value,
    pub(crate) launch: Option<ApprovedLaunch>,
}

impl ApprovedLaunch {
    pub(crate) fn command(&self) -> Command {
        let mut command = home_command(
            &self.executable,
            self.args.iter().any(|arg| arg == "--use-https-proxy"),
        );
        command.args(&self.args);
        command
    }
}

fn home_command(executable: &Path, allow_proxy: bool) -> Command {
    let mut command = Command::new(executable);
    command.env_clear().env("PYTHONDONTWRITEBYTECODE", "1");
    for key in ["HOME", "PATH", "TMPDIR", "LANG", "LC_ALL"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    if allow_proxy {
        for key in ["HTTPS_PROXY", "https_proxy"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
    }
    command
}

impl HomeLink {
    pub(crate) fn model(&self) -> &str {
        &self.model
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(cfg!(target_os = "linux"), "homeLink requires Linux");
        ensure!(
            [&self.name, &self.profile, &self.model]
                .into_iter()
                .all(|value| {
                    !value.is_empty()
                        && value.len() <= 128
                        && !value.starts_with('-')
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
                })
                && safe_label(&self.label)
                && safe_label(&self.account_label),
            "Invalid homeLink name, profile, model or display label"
        );
        ensure!(
            digest(&self.review_id),
            "homeLink.reviewId must be the exact approved Home review ID"
        );
        ensure!(
            self.restriction
                .as_deref()
                .is_none_or(|value| matches!(value, "high" | "medium" | "low")),
            "homeLink.restriction must be high, medium or low"
        );
        ensure!(
            self.deny_read.len() <= 16,
            "Too many homeLink.denyRead entries"
        );
        for path in [&self.executable, &self.source, &self.codex_home]
            .into_iter()
            .chain(self.additional_write_root.iter())
            .chain(self.mcp_config.iter())
            .chain(&self.deny_read)
        {
            ensure!(
                path.is_absolute()
                    && path.to_str().is_some_and(|value| {
                        value.len() <= 4096 && !value.chars().any(char::is_control)
                    })
                    && !path
                        .components()
                        .any(|part| matches!(part, std::path::Component::ParentDir)),
                "homeLink selectors must be absolute, representable local paths"
            );
        }
        Ok(())
    }

    pub(crate) fn validate_scope(&self, workspace: &Path, protected: [&Path; 2]) -> Result<()> {
        let executable = self
            .executable
            .canonicalize()
            .unwrap_or_else(|_| self.executable.clone());
        for root in std::iter::once(workspace).chain(self.additional_write_root.as_deref()) {
            let root = root.canonicalize().unwrap_or_else(|_| root.to_owned());
            ensure!(
                !executable.starts_with(&root)
                    && !self.executable.starts_with(&root)
                    && protected
                        .iter()
                        .all(|path| !path.starts_with(&root) && !root.starts_with(path)),
                "homeLink workspace and additional directory must be separate from Messaging state and the Home executable"
            );
        }
        ensure!(
            protected
                .iter()
                .all(|path| !path.starts_with(&self.codex_home)
                    && !self.codex_home.starts_with(path)),
            "homeLink.codexHome must be separate from Messaging state"
        );
        Ok(())
    }

    fn args(&self, workspace: &Path) -> Vec<String> {
        let mut args = vec![
            "run-hermes".into(),
            self.name.clone(),
            "--app-server".into(),
        ];
        for (flag, value) in [
            ("--source", self.source.to_string_lossy().as_ref()),
            ("--profile", self.profile.as_str()),
            ("--workspace", workspace.to_string_lossy().as_ref()),
            ("--codex-home", self.codex_home.to_string_lossy().as_ref()),
            ("--model", self.model.as_str()),
            (
                "--restriction",
                self.restriction.as_deref().unwrap_or("medium"),
            ),
        ] {
            args.extend([flag.into(), value.into()]);
        }
        for (flag, path) in [
            ("--additional-write-root", &self.additional_write_root),
            ("--mcp-config", &self.mcp_config),
        ] {
            if let Some(path) = path {
                args.extend([flag.into(), path.to_string_lossy().into_owned()]);
            }
        }
        for path in &self.deny_read {
            args.extend(["--deny-read".into(), path.to_string_lossy().into_owned()]);
        }
        if self.include_memory {
            args.push("--include-memory".into());
        }
        if self.use_https_proxy {
            args.push("--use-https-proxy".into());
        }
        args
    }

    pub(crate) fn identity(&self, workspace: &Path) -> Result<String> {
        let encoded = serde_json::to_vec(&(
            &self.owner,
            &self.executable,
            self.args(workspace),
            &self.review_id,
        ))?;
        Ok(format!("home-codex-sha256:{:x}", Sha256::digest(encoded)))
    }

    pub(crate) async fn preview(&self, workspace: &Path) -> Result<Preview> {
        let _permit = PREVIEWS
            .try_acquire()
            .context("Home preview is busy. Try again shortly.")?;
        let args = self.args(workspace);
        let report = tokio::time::timeout(Duration::from_secs(10), async {
            let mut child = home_command(&self.executable, self.use_https_proxy)
                .args(&args)
                .current_dir(workspace)
                .kill_on_drop(true)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?;
            let mut output = Vec::new();
            child
                .stdout
                .take()
                .context(UNAVAILABLE)?
                .take(256 * 1024 + 1)
                .read_to_end(&mut output)
                .await?;
            ensure!(output.len() <= 256 * 1024, "{UNAVAILABLE}");
            parse_preview_output(child.wait().await?.code(), &output)
        })
        .await
        .ok()
        .and_then(Result::ok)
        .context(LinkFailure::Unavailable)?;
        self.check_preview(workspace, args, &report)
            .map_err(|_| LinkFailure::Unavailable.into())
    }

    fn check_preview(
        &self,
        workspace: &Path,
        mut args: Vec<String>,
        report: &Value,
    ) -> Result<Preview> {
        let link = &report["link"];
        let fs = &link["filesystem"];
        let restriction = self.restriction.as_deref().unwrap_or("medium");
        let access = if restriction == "high" {
            "read"
        } else {
            "write"
        };
        let policy = match restriction {
            "high" => "soulsteads-linked-high",
            "low" => "soulsteads-linked-low",
            _ => "soulsteads-linked",
        };
        let revision = link["selection_digest"]
            .as_str()
            .filter(|value| digest(value))
            .context(UNAVAILABLE)?;
        ensure!(
            report["status"] == "native-launch-preview"
                && report["profile"] == self.profile
                && link["launch_mode"] == "app-server-stdio"
                && link["account"] == "explicit-private-native-codex-chatgpt-sign-in"
                && link["model"] == self.model
                && link["restriction"] == restriction
                && link["native_permission_profile"] == policy
                && link["approvals"] == "native-no-escalation"
                && fs["workspace"]
                    .as_str()
                    .is_some_and(|value| Path::new(value) == workspace)
                && fs["workspace_access"] == access
                && fs["shell_network"] == false
                && link["source_identity"].as_str().is_some_and(digest),
            "{UNAVAILABLE}"
        );
        let blocked = link["blocking_capabilities"]
            .as_array()
            .context(UNAVAILABLE)?;
        let blockers = capability_blockers(blocked);
        let approved = blocked.is_empty() && link["review_id"] == self.review_id;
        let token = self.identity(workspace)?;
        let files = ["SOUL.md", "AGENTS.md", "USER.md", "MEMORY.md"]
            .into_iter()
            .filter(|name| {
                report["files"]
                    .as_array()
                    .is_some_and(|files| files.iter().any(|item| item == name))
            })
            .collect::<Vec<_>>();
        let skills = report["skills"].as_array().context(UNAVAILABLE)?;
        let skill_names = skills
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| safe_label(name))
            .take(16)
            .collect::<Vec<_>>();
        let view = json!({
            "label": self.label,
            "accountLabel": self.account_label,
            "approved": approved,
            "token": approved.then_some(token),
            "message": if !blocked.is_empty() { Some("Home reports blocked capabilities. Resolve them in the local Home review, then preview again.") }
                else if !approved { Some(REAPPROVE) } else { None },
            "remedy": (!approved).then_some("review-approval"),
            "blockers": blockers,
            "sourceRevision": &revision[..12],
            "model": self.model,
            "restriction": restriction,
            "workspaceAccess": access,
            "additionalWriteRoot": fs["additional_write_root"].is_string(),
            "readDenials": fs["deny_read"].as_array().map_or(0, Vec::len),
            "instructions": files,
            "projectInstructions": link["project_instructions"] == "native",
            "skillCount": skills.len(),
            "skills": skill_names,
            "mcp": link["mcp"] == "native-explicit-stdio-policy",
            "memory": link["curated_memory"] == "selected",
            "policy": policy,
        });
        let launch = approved.then(|| {
            args.extend(["--launch".into(), self.review_id.clone()]);
            ApprovedLaunch {
                executable: self.executable.clone(),
                args,
                workspace: workspace.to_owned(),
                model: self.model.clone(),
                policy: policy.into(),
            }
        });
        Ok(Preview { view, launch })
    }
}

fn parse_preview_output(exit_code: Option<i32>, output: &[u8]) -> Result<Value> {
    let report: Value = serde_json::from_slice(output)?;
    let blockers = report["link"]["blocking_capabilities"]
        .as_array()
        .context(UNAVAILABLE)?;
    // Home emits a typed preview and exits 1 for an incompatible selection.
    // Other nonzero exits and inconsistent output cannot authorize a launch.
    ensure!(
        exit_code == Some(i32::from(!blockers.is_empty())),
        "{UNAVAILABLE}"
    );
    Ok(report)
}

fn capability_blockers(blocked: &[Value]) -> Vec<Value> {
    let mut findings = Vec::new();
    for blocker in blocked {
        let (label, remedy) = match blocker.as_str() {
            Some("codex-sign-in-missing") => (
                "Codex sign-in",
                "Sign in to the dedicated Codex account locally, then preview again.",
            ),
            Some("mcp") => (
                "MCP tools",
                "Review the supported local MCP policy and the selected restriction in Home.",
            ),
            Some("permissions") => (
                "Permissions",
                "Resolve the source permission requirements in the local Home review.",
            ),
            Some("tools") => (
                "Tools",
                "Review the source tool settings and supported Home tools locally.",
            ),
            Some("external-memory") => (
                "External memory",
                "Review memory with Home. This launch can include explicitly selected curated memory.",
            ),
            Some("curated-memory-missing") => (
                "Curated memory",
                "Provide the selected memory file or omit curated memory in a fresh local review.",
            ),
            Some("skills") => (
                "Skills",
                "Fix the incompatible skill entries found by the local Home review.",
            ),
            Some("skill-catalog-limit") => (
                "Skill catalog",
                "Reduce the skill catalog used by the reviewed profile and preview again.",
            ),
            Some("identity-context-limit") => (
                "Profile instructions",
                "Reduce the reviewed identity and instruction content and preview again.",
            ),
            Some("terminal") => (
                "Terminal settings",
                "Review the profile's terminal requirements in Home for native Codex compatibility.",
            ),
            Some("delegation") => (
                "Delegation",
                "Review the profile locally. Delegation is disabled in linked Codex.",
            ),
            Some("runtime-settings" | "unknown-configuration") => (
                "Runtime settings",
                "Review the unsupported source settings in Home before approving the launch.",
            ),
            _ => (
                "Other capability",
                "Inspect the local Home review for the exact finding.",
            ),
        };
        let finding = json!({"label": label, "remedy": remedy});
        if !findings.contains(&finding) {
            findings.push(finding);
        }
        if findings.len() >= 16 {
            break;
        }
    }
    findings
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn safe_label(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 80
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " ._-".contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_home_preview_requires_consistent_status_and_redacts_unknown_findings() {
        let blocked = br#"{"link":{"blocking_capabilities":["delegation","/private/synthetic-path","different-unknown"]}}"#;
        let report = parse_preview_output(Some(1), blocked).unwrap();
        assert!(parse_preview_output(Some(0), blocked).is_err());
        assert!(parse_preview_output(Some(2), blocked).is_err());
        assert!(parse_preview_output(Some(1), b"{}").is_err());
        assert!(
            parse_preview_output(Some(1), br#"{"link":{"blocking_capabilities":[]}}"#).is_err()
        );
        let findings =
            capability_blockers(report["link"]["blocking_capabilities"].as_array().unwrap());
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0]["label"], "Delegation");
        assert_eq!(findings[1]["label"], "Other capability");
        assert!(
            !json!(findings)
                .to_string()
                .contains("/private/synthetic-path")
        );
    }
}
