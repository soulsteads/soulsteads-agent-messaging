//! Opt-in private browser workspace. Its listener and stores are separate from the widget.

use crate::{gateway::Agent, private_journal::Disk};
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    directory: PathBuf,
    owner: String,
    origin: String,
    agents: Vec<String>,
    #[serde(default, rename = "toolApprovals")]
    pub(crate) tool_approvals: bool,
}

impl Config {
    pub fn includes(&self, id: &str) -> bool {
        self.agents.iter().any(|agent| agent == id)
    }

    pub(crate) fn config_url(&self) -> Option<String> {
        self.valid_origin()
            .then(|| format!("{}/config", self.origin))
    }

    fn valid_origin(&self) -> bool {
        !self.origin.contains('*')
            && url::Url::parse(&self.origin).is_ok_and(|url| {
                url.scheme() == "https" && url.origin().ascii_serialization() == self.origin
            })
    }

    fn validate_directory(&self) -> Result<()> {
        validate_private_directory(&self.directory)?;
        #[cfg(unix)]
        std::os::unix::net::SocketAddr::from_pathname(self.socket_path()).map_err(|_| {
            anyhow::anyhow!(
                "Workspace socket path is too long; use a shorter privateWorkspace.directory"
            )
        })?;
        Ok(())
    }

    #[cfg(unix)]
    fn socket_path(&self) -> PathBuf {
        self.directory.join("workspace.sock")
    }

    pub(crate) fn validate(&self, state_dir: &Path, agents: &[Agent]) -> Result<()> {
        self.validate_directory()?;
        ensure!(
            !self.directory.starts_with(state_dir) && !state_dir.starts_with(&self.directory),
            "privateWorkspace.directory must be separate from stateDir"
        );
        ensure!(
            !self.owner.is_empty()
                && self.owner.len() <= 128
                && self
                    .owner
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.@-".contains(&b)),
            "privateWorkspace.owner must be an exact, nonempty proxy username"
        );
        ensure!(
            self.valid_origin(),
            "privateWorkspace.origin must be an exact HTTPS origin"
        );
        ensure!(
            self.agents.len() <= 32
                && self
                    .agents
                    .iter()
                    .enumerate()
                    .all(|(index, id)| !self.agents[..index].contains(id)
                        && agents.iter().any(|agent| &agent.id == id)),
            "privateWorkspace.agents must list distinct configured gateway agents"
        );
        for agent in agents.iter().filter(|agent| self.includes(&agent.id)) {
            let allowed = crate::config::strings(&agent.config["web"], "allowedUsers");
            let denied = crate::config::strings(&agent.config["web"], "ignoreUsers");
            ensure!(
                (allowed.is_empty() || allowed.contains(&self.owner))
                    && !denied.contains(&self.owner),
                "Workspace owner must meet the selected agent's Web admission settings"
            );
        }
        Ok(())
    }
}

pub(crate) fn validate_private_directory(path: &Path) -> Result<()> {
    Disk::validate_directory(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and does not change process state.
        let uid = unsafe { libc::geteuid() };
        // Under a root-owned sticky directory, untrusted users cannot replace
        // the next component, which must itself have a trusted owner.
        let parents: Vec<_> = path.ancestors().skip(1).collect();
        for parent in parents.into_iter().rev() {
            let m = std::fs::symlink_metadata(parent)?;
            ensure!(
                m.is_dir()
                    && (m.uid() == uid || m.uid() == 0)
                    && (m.mode() & 0o022 == 0 || m.uid() == 0 && m.mode() & 0o1000 != 0),
                "Workspace state directory ancestry must be controlled by root or the service user"
            );
        }
    }
    Ok(())
}

#[cfg(unix)]
mod server;
#[cfg(unix)]
pub use server::Workspace;
