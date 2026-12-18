//! Opt-in private browser workspace. Its listener and stores are separate from the widget.

use crate::{gateway::Agent, private_journal::Disk};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    directory: PathBuf,
    owner: String,
    origin: String,
    agents: Vec<String>,
    #[serde(default, rename = "toolApprovals")]
    pub(crate) tool_approvals: bool,
    #[serde(default, rename = "browserLogin")]
    browser_login: bool,
    #[serde(
        default,
        rename = "configurationEditor",
        deserialize_with = "optional_configuration_editor"
    )]
    configuration_editor: Option<bool>,
}

fn optional_configuration_editor<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    bool::deserialize(deserializer).map(Some)
}

impl Config {
    pub fn configuration_editor_required(&self) -> bool {
        self.configuration_editor == Some(true)
    }

    pub fn configuration_editor_enabled(&self) -> Result<bool> {
        Ok(self.configuration_editor != Some(false)
            && self.browser_login
            && self.listener_address()?.is_some())
    }

    pub fn includes(&self, id: &str) -> bool {
        self.agents.iter().any(|agent| agent == id)
    }

    fn listener_address(&self) -> Result<Option<SocketAddrV4>> {
        let url = url::Url::parse(&self.origin)
            .ok()
            .filter(|url| {
                !self.origin.contains('*') && url.origin().ascii_serialization() == self.origin
            })
            .context(
                "privateWorkspace.origin must be an exact HTTPS origin or http://127.0.0.1:PORT",
            )?;
        let address = match url.scheme() {
            "https" => None,
            "http" => {
                let port = url.port();
                ensure!(
                    url.host() == Some(url::Host::Ipv4(Ipv4Addr::LOCALHOST))
                        && port.is_some_and(|port| port >= 1024),
                    "Private workspace HTTP requires http://127.0.0.1:PORT with a port of 1024 or higher"
                );
                ensure!(
                    self.browser_login,
                    "Private workspace HTTP requires browserLogin: true"
                );
                Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port.unwrap()))
            }
            _ => anyhow::bail!(
                "privateWorkspace.origin must be an exact HTTPS origin or http://127.0.0.1:PORT"
            ),
        };
        validate_private_directory(&self.directory)?;
        #[cfg(unix)]
        if address.is_none() {
            std::os::unix::net::SocketAddr::from_pathname(self.socket_path()).map_err(|_| {
                anyhow::anyhow!(
                    "Workspace socket path is too long; use a shorter privateWorkspace.directory"
                )
            })?;
        }
        Ok(address)
    }

    #[cfg(unix)]
    fn socket_path(&self) -> PathBuf {
        self.directory.join("workspace.sock")
    }

    /// Return the reserved loopback port, if any, after validating the manifest.
    pub(crate) fn validate(&self, state_dir: &Path, agents: &[Agent]) -> Result<Option<u16>> {
        let http_port = self.listener_address()?.map(|address| address.port());
        ensure!(
            !self.configuration_editor_required() || (http_port.is_some() && self.browser_login),
            "The configuration editor requires loopback HTTP and browserLogin"
        );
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
            "privateWorkspace.owner must be an exact, nonempty username"
        );

        ensure!(
            !self.agents.is_empty()
                && self.agents.len() <= 32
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
        Ok(http_port)
    }

    /// Requires only verifier metadata; preflight never opens the verifier or journal.
    #[cfg(unix)]
    pub fn check_login_readiness(&self) -> Result<()> {
        if self.browser_login {
            login::check_verifier_metadata(&self.directory)?;
        }
        Ok(())
    }
}

pub(crate) fn validate_private_directory(path: &Path) -> Result<()> {
    Disk::validate_directory(path)?;
    validate_private_ancestry(path)
}

fn validate_private_ancestry(path: &Path) -> Result<()> {
    #[cfg(not(unix))]
    let _ = path;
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
mod configuration;
#[cfg(unix)]
mod configuration_fields;
#[cfg(unix)]
pub use configuration::ConfigurationEditor;
#[cfg(unix)]
mod login;
#[cfg(unix)]
pub use login::issue_access_key;
#[cfg(unix)]
mod server;
#[cfg(unix)]
pub use server::Workspace;

#[cfg(unix)]
pub mod setup;
