//! Host-approved directory choices. Detection is advisory and never reads file contents.
use super::validate_private_ancestry;
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::ErrorKind,
    os::unix::fs::MetadataExt,
    path::Path,
};

pub(super) type Choices = BTreeMap<String, DirectoryChoice>;
pub(super) type Catalog = BTreeMap<String, Choices>;
pub(super) const DEFAULT: &str = "@default";

pub(super) fn selection<'a>(choices: &'a Choices, configured: &str) -> Option<&'a str> {
    if configured.is_empty() {
        Some(DEFAULT)
    } else {
        choices
            .iter()
            .find(|(_, choice)| choice.workdir() == configured)
            .filter(|(_, choice)| choice.inspect().is_ok_and(|(_, usable)| usable))
            .map(|(id, _)| id.as_str())
    }
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DirectoryChoice {
    path: String,
    working_directory: Option<String>,
}

pub(super) fn valid_choices(choices: &Choices, protected: [&Path; 2]) -> bool {
    let mut workdirs = BTreeSet::new();
    !choices.is_empty()
        && choices.len() <= 16
        && choices.iter().all(|(id, choice)| {
            !id.is_empty()
                && id.len() <= 64
                && id.as_bytes()[0].is_ascii_alphanumeric()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && valid_path(&choice.path, &protected)
                && valid_path(choice.workdir(), &protected)
                && workdirs.insert(choice.workdir())
        })
}

fn valid_path(raw: &str, protected: &[&Path]) -> bool {
    let path = Path::new(raw);
    raw.len() <= 4096
        && path.is_absolute()
        && !raw.contains("{env:")
        && !raw.chars().any(char::is_control)
        && raw
            .split('/')
            .skip(1)
            .all(|part| !matches!(part, "" | "." | ".."))
        && protected
            .iter()
            .all(|p| !path.starts_with(p) && !p.starts_with(path))
}

fn trusted_directory(path: &Path) -> Result<()> {
    validate_private_ancestry(path)?;
    let metadata = fs::symlink_metadata(path)?;
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    ensure!(
        metadata.is_dir()
            && (metadata.uid() == uid || metadata.uid() == 0)
            && metadata.mode() & 0o022 == 0,
        "Agent directory is not controlled by root or the service user"
    );
    Ok(())
}

fn marker(path: &Path, directory: bool) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                !metadata.file_type().is_symlink(),
                "Agent directory marker is a symlink"
            );
            Ok(if directory {
                metadata.is_dir()
            } else {
                metadata.is_file()
            })
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[derive(Clone, Copy)]
pub(super) struct Detection {
    pub kind: &'static str,
    profile: bool,
}

fn detect(path: &Path) -> Result<Detection> {
    let file = |name| marker(&path.join(name), false);
    let dir = |name| marker(&path.join(name), true);
    let soulsteads = file("soulsteads.json")?;
    let named_hermes = path.file_name().is_some_and(|name| name == ".hermes")
        || path
            .parent()
            .is_some_and(|parent| parent.ends_with(".hermes/profiles"));
    let hermes = file("profile.yaml")? && (named_hermes || file("config.yaml")?)
        || file("config.yaml")?
            && (named_hermes || file("state.db")? || (dir("memories")? && file("SOUL.md")?))
        || named_hermes && (file("SOUL.md")? || file("state.db")?);
    let openclaw_profile = file("openclaw.json")?;
    let openclaw = openclaw_profile
        || file("openclaw-workspace-state.json")?
        || (dir(".openclaw")? && file(".openclaw/workspace-state.json")?)
        || match (path.file_name().and_then(|s| s.to_str()), path.parent()) {
            (Some(name), Some(parent)) if name == "workspace" || name.starts_with("workspace-") => {
                let conventional = parent
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|s| s == ".openclaw" || s.starts_with(".openclaw-"));
                conventional && marker(&parent.join("openclaw.json"), false)?
            }
            _ => false,
        };
    let kind = match (soulsteads, hermes, openclaw) {
        (true, false, false) => "soulsteads",
        (false, true, false) => "hermes",
        (false, false, true) => "openclaw",
        (false, false, false) => {
            if file("IDENTITY.md")? && file("SOUL.md")? && file("AGENTS.md")? {
                "unconfirmed"
            } else {
                "custom"
            }
        }
        _ => "unconfirmed",
    };
    Ok(Detection {
        kind,
        profile: hermes || openclaw_profile,
    })
}

impl DirectoryChoice {
    pub(super) fn workdir(&self) -> &str {
        self.working_directory.as_deref().unwrap_or(&self.path)
    }

    pub(super) fn inspect(&self) -> Result<(Detection, bool)> {
        let path = Path::new(&self.path);
        trusted_directory(path)?;
        let mut detected = detect(path)?;
        let cwd = Path::new(self.workdir());
        let usable = if cwd == path {
            !detected.profile
        } else if detected.profile && path.starts_with(cwd) {
            false
        } else {
            trusted_directory(cwd)
                .and_then(|_| detect(cwd))
                .is_ok_and(|directory| {
                    if directory.kind == "unconfirmed" {
                        detected.kind = "unconfirmed";
                    }
                    !directory.profile
                })
        };
        Ok((detected, usable))
    }
}

pub(crate) fn check_working_directory(path: &Path) -> Result<()> {
    trusted_directory(path)?;
    ensure!(
        !detect(path)?.profile,
        "Working directory is now an agent profile"
    );
    Ok(())
}

pub(crate) fn check_launch<'a>(command: &str, env: impl Fn(&str) -> Option<&'a str>) -> Result<()> {
    let independent = |executable: &str| {
        !executable.is_empty() && (Path::new(executable).is_absolute() || !executable.contains('/'))
    };
    let inherited_path = env("PATH")
        .is_none()
        .then(|| std::env::var_os("PATH"))
        .flatten();
    let path = env("PATH").map(OsStr::new).or(inherited_path.as_deref());
    // Standalone adapters and site wrappers can also use these overrides.
    const NATIVE_EXECUTABLES: &[&str] = &[
        "OPENCODE_PATH",
        "CODEX_PATH",
        "CLAUDE_CODE_EXECUTABLE",
        "CLAUDE_PATH",
        "PI_PATH",
        "PI_ACP_PI_COMMAND",
    ];
    ensure!(
        independent(command)
            && path.is_none_or(|path| std::env::split_paths(path).all(|part| part.is_absolute()))
            && NATIVE_EXECUTABLES
                .iter()
                .filter_map(|key| env(key))
                .all(independent),
        "Workspace directory choices require a backend executable and PATH independent of the working directory"
    );
    Ok(())
}
