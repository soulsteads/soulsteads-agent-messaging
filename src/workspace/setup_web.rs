//! Offline, bounded backend selection in an authenticated setup-only Workspace.
//! The browser can choose a fixed backend ID and an opaque observed identity,
//! not a command, directory path, environment value or provider destination.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    ffi::{CString, OsStr},
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};
use uuid::Uuid;

const BACKENDS: &[(&str, &str, &str)] = &[
    ("codex", "Codex", "CODEX_PATH"),
    ("claude", "Claude Code", "CLAUDE_CODE_EXECUTABLE"),
    ("opencode", "OpenCode", "OPENCODE_PATH"),
    ("pi", "Pi", "PI_PATH"),
];

struct Launcher {
    path: PathBuf,
    search: String,
    selection: String,
}

fn owner_controlled(metadata: &fs::Metadata) -> bool {
    // SAFETY: geteuid has no preconditions and does not change process state.
    let uid = unsafe { libc::geteuid() };
    metadata.uid() == 0 || metadata.uid() == uid
}

fn trusted_directory(path: &Path) -> bool {
    path.is_absolute()
        && path.canonicalize().ok().as_deref() == Some(path)
        && super::validate_private_ancestry(path).is_ok()
        && fs::symlink_metadata(path).is_ok_and(|metadata| {
            metadata.is_dir() && owner_controlled(&metadata) && metadata.mode() & 0o022 == 0
        })
}

fn safe_entries(environment: &BTreeMap<String, String>) -> Vec<PathBuf> {
    let Some(path) = environment
        .get("PATH")
        .filter(|text| text.len() <= 64 * 1024)
    else {
        return Vec::new();
    };
    // No implicit cwd or environment expansion. Do not inspect arbitrary
    // browser input; only the service's original absolute, trusted PATH.
    std::env::split_paths(OsStr::new(path))
        .take(256)
        .filter(|entry| trusted_directory(entry))
        .collect()
}

fn trusted_launcher(entry: &Path, backend: &str, search: &str, nonce: Uuid) -> Option<Launcher> {
    let named = entry.join(backend);
    let link = fs::symlink_metadata(&named).ok()?;
    if !owner_controlled(&link)
        || (!link.file_type().is_symlink() && (!link.is_file() || link.mode() & 0o022 != 0))
    {
        return None;
    }
    let path = named.canonicalize().ok()?;
    if super::validate_private_ancestry(&path).is_err() {
        return None;
    }
    let metadata = fs::symlink_metadata(&path).ok()?;
    if !metadata.is_file() || !owner_controlled(&metadata) || metadata.mode() & 0o022 != 0 {
        return None;
    }
    let cpath = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: cpath is NUL-terminated. Check executable permission for the
    // effective service identity without executing or reading the program.
    if unsafe { libc::faccessat(libc::AT_FDCWD, cpath.as_ptr(), libc::X_OK, libc::AT_EACCESS) } != 0
    {
        return None;
    }
    // Bind the selection to the exact host-observed canonical file and its
    // identity/metadata, not just a backend name or a browser-provided path.
    let mut hash = Sha256::new();
    hash.update(nonce.as_bytes());
    hash.update(backend.as_bytes());
    hash.update(path.as_os_str().as_bytes());
    hash.update(search.as_bytes());
    for value in [
        metadata.dev(),
        metadata.ino(),
        metadata.uid().into(),
        metadata.mode().into(),
        metadata.len(),
        metadata.mtime().cast_unsigned(),
        metadata.mtime_nsec().cast_unsigned(),
        metadata.ctime().cast_unsigned(),
        metadata.ctime_nsec().cast_unsigned(),
    ] {
        hash.update(value.to_le_bytes());
    }
    Some(Launcher {
        path,
        search: search.to_owned(),
        selection: format!("{:x}", hash.finalize()),
    })
}

fn find(backend: &str, environment: &BTreeMap<String, String>, nonce: Uuid) -> Option<Launcher> {
    if !BACKENDS.iter().any(|(id, _, _)| *id == backend) {
        return None;
    }
    let entries = safe_entries(environment);
    let search = std::env::join_paths(&entries).ok()?.into_string().ok()?;
    entries
        .iter()
        .find_map(|entry| trusted_launcher(entry, backend, &search, nonce))
}

pub(super) fn candidates(environment: &BTreeMap<String, String>, nonce: Uuid) -> Vec<Value> {
    BACKENDS
        .iter()
        .map(|(backend, label, _)| {
            let launcher = find(backend, environment, nonce);
            json!({"id":backend,"label":label,"available":launcher.is_some(),
            "selection":launcher.map(|item|item.selection)})
        })
        .collect()
}

pub(super) fn complete(
    root: &Path,
    port: u16,
    raw: &Value,
    backend: &str,
    selection: &str,
    environment: &BTreeMap<String, String>,
    nonce: Uuid,
) -> Result<Value> {
    // Browser completion never creates arbitrary directories, changes a
    // configured Workspace, or turns on a running backend.
    for directory in [
        root,
        &root.join("state"),
        &root.join("state/local"),
        &root.join("workspace"),
        &root.join("files"),
    ] {
        super::validate_private_directory(directory)?;
    }
    ensure!(
        *raw == super::setup::manifest(root, None, port, None)?,
        "Expected unchanged setup-only Workspace"
    );
    let (_, _, key) = BACKENDS
        .iter()
        .find(|(id, _, _)| *id == backend)
        .context("Unsupported setup backend")?;
    let launcher = find(backend, environment, nonce)
        .context("Backend is not installed at a trusted location")?;
    ensure!(
        launcher.selection == selection,
        "Backend launcher changed since it was reviewed"
    );
    let mut profile_env = serde_json::Map::new();
    profile_env.insert(
        (*key).into(),
        json!(
            launcher
                .path
                .to_str()
                .context("Launcher must use a UTF-8 path")?
        ),
    );
    profile_env.insert("PATH".into(), json!(launcher.search));
    let mut profiles = serde_json::Map::new();
    profiles.insert(
        backend.into(),
        json!({"command":format!("builtin:{backend}"),"args":[],"env":profile_env}),
    );
    let acp = json!({"defaultBackend":backend,"agentHome":root.join("files"),"backends":profiles});
    let mut candidate = super::setup::manifest(root, Some(acp), port, None)?;
    candidate["privateWorkspace"]["configurationEditor"] = true.into();
    // Validate the full existing gateway contract and trusted descriptors.
    crate::gateway::Gateway::load(candidate.clone(), environment)?;
    Ok(candidate)
}
