//! Offline, bounded backend selection in an authenticated setup-only Workspace.
//! The browser can choose a fixed backend ID and an opaque observed identity,
//! not a command, directory path, environment value or provider destination.
use crate::backend::{
    harness_generated::{self, ProviderKind},
    harness_provider,
};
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
    ("soulsteads", "Soulsteads Agent Harness", ""),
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
    let name = if backend == "soulsteads" {
        "soulsteads-harness"
    } else {
        backend
    };
    let named = entry.join(name);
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

fn endpoint(environment: &BTreeMap<String, String>) -> Option<&str> {
    environment
        .get(harness_generated::ENDPOINT_ENV)
        .map(String::as_str)
        .filter(|endpoint| harness_provider::valid_endpoint(endpoint))
}
fn host_key(environment: &BTreeMap<String, String>) -> Option<&str> {
    environment
        .get(harness_generated::KEY_ENV)
        .map(String::as_str)
        .filter(|value| harness_generated::valid_key(value))
}
fn harness_selection(launcher: &Launcher, endpoint: &str, host_key_available: bool) -> String {
    // The host explicitly admitted this exact destination through its startup
    // environment. The browser can choose the observed admission, not a URL.
    let mut hash = Sha256::new();
    hash.update(launcher.selection.as_bytes());
    hash.update((endpoint.len() as u64).to_le_bytes());
    hash.update(endpoint.as_bytes());
    hash.update([u8::from(host_key_available)]);
    format!("{:x}", hash.finalize())
}

pub(super) fn candidates(environment: &BTreeMap<String, String>, nonce: Uuid) -> Vec<Value> {
    BACKENDS.iter().map(|(backend,label,_)|{
        let launcher=find(backend,environment,nonce);
        if *backend=="soulsteads" {
            let admitted=endpoint(environment);
            let host_key_available=host_key(environment).is_some();
            let selection=launcher.as_ref().zip(admitted).map(|(launcher,endpoint)|harness_selection(launcher,endpoint,host_key_available));
            json!({"id":backend,"label":label,"available":selection.is_some(),"selection":selection,
                "launcherAvailable":launcher.is_some(),"providerEndpoint":admitted,"hostCredentialAvailable":host_key_available})
        } else {
            json!({"id":backend,"label":label,"available":launcher.is_some(),"selection":launcher.map(|item|item.selection)})
        }
    }).collect()
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct HarnessInput {
    kind: ProviderKind,
    model: String,
    authentication: Authentication,
    api_key: Option<String>,
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
enum Authentication {
    None,
    Host,
    Provided,
}

fn prepare_harness(
    root: &Path,
    launcher: &Launcher,
    endpoint: &str,
    input: HarnessInput,
    host_key: Option<&str>,
    replacement: Option<harness_generated::Replacement>,
) -> Result<harness_generated::Prepared> {
    let key = match (input.authentication, input.api_key.as_deref()) {
        (Authentication::None, None) => None,
        (Authentication::Host, None) => {
            host_key.context("Host model credential is not available")?;
            Some("{env:HARNESS_API_KEY}")
        }
        (Authentication::Provided, Some(value)) if harness_generated::valid_key(value) => {
            Some(value)
        }
        _ => anyhow::bail!("Invalid model credential selection"),
    };
    let actual_key = match key {
        Some("{env:HARNESS_API_KEY}") => host_key,
        other => other,
    };
    ensure!(
        !actual_key.is_some_and(|key| input.model.contains(key) || endpoint.contains(key)),
        "Credential cannot be part of model metadata"
    );
    harness_generated::prepare(
        root,
        &launcher.path,
        &launcher.search,
        endpoint,
        &input.model,
        input.kind,
        key,
        replacement,
    )
}

fn replacement_launcher(
    profile: &Value,
    environment: &BTreeMap<String, String>,
    nonce: Uuid,
) -> Result<(Launcher, String, bool)> {
    let current = harness_generated::Generated::read(profile)?
        .context("A generated native Harness profile is required")?;
    let admitted = endpoint(environment).context("Explicit host model endpoint is missing")?;
    ensure!(
        current.endpoint() == admitted,
        "Current destination is not explicitly approved in the service environment"
    );
    let launcher =
        find("soulsteads", environment, nonce).context("Native Harness launcher is unavailable")?;
    ensure!(
        profile["command"].as_str().map(Path::new) == Some(launcher.path.as_path()),
        "Native launcher identity changed; use a reviewed host profile"
    );
    Ok((
        launcher,
        admitted.to_owned(),
        host_key(environment).is_some(),
    ))
}
pub(super) fn replacement_offer(
    profile: &Value,
    environment: &BTreeMap<String, String>,
    nonce: Uuid,
) -> Value {
    match replacement_launcher(profile, environment, nonce) {
        Ok((launcher, endpoint, host)) => {
            json!({"available":true,"selection":harness_selection(&launcher,&endpoint,host),"providerEndpoint":endpoint,"hostCredentialAvailable":host})
        }
        Err(_) => json!({"available":false,"reason":"hostApprovalRequired"}),
    }
}
pub(super) fn prepare_replacement(
    root: &Path,
    profile: &Value,
    selection: &str,
    input: HarnessInput,
    previous: Option<Uuid>,
    environment: &BTreeMap<String, String>,
    nonce: Uuid,
) -> Result<harness_generated::Prepared> {
    let (launcher, endpoint, host) = replacement_launcher(profile, environment, nonce)?;
    ensure!(
        harness_selection(&launcher, &endpoint, host) == selection,
        "Model profile approval changed; review again"
    );
    prepare_harness(
        root,
        &launcher,
        &endpoint,
        input,
        host_key(environment),
        Some(harness_generated::Replacement {
            previous_conversation: previous,
        }),
    )
}

/// Stopped host replacement uses the same exact endpoint/launcher offer.
pub(super) fn prepare_host_replacement(
    root: &Path,
    profile: &Value,
    protocol: &str,
    model: &str,
    use_host_key: bool,
    previous: Option<Uuid>,
    environment: &BTreeMap<String, String>,
) -> Result<harness_generated::Prepared> {
    let kind = match protocol {
        "openai-compat" => ProviderKind::OpenAiCompat,
        "openai-responses" => ProviderKind::OpenAiResponses,
        _ => anyhow::bail!("Unsupported provider protocol"),
    };
    let nonce = Uuid::new_v4();
    let (launcher, endpoint, host) = replacement_launcher(profile, environment, nonce)?;
    let selection = harness_selection(&launcher, &endpoint, host);
    prepare_replacement(root, profile, &selection, HarnessInput {
        kind, model: model.to_owned(),
        authentication: if use_host_key { Authentication::Host } else { Authentication::None },
        api_key: None,
    }, previous, environment, nonce)
}

pub(super) struct Completion {
    pub(super) manifest: Value,
    pub(super) generated: Option<tempfile::TempDir>,
}

pub(super) fn complete(
    root: &Path,
    port: u16,
    raw: &Value,
    backend: &str,
    selection: &str,
    harness: Option<HarnessInput>,
    environment: &BTreeMap<String, String>,
    nonce: Uuid,
) -> Result<Completion> {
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
    let mut profiles = serde_json::Map::new();
    let mut generated = None;
    if backend == "soulsteads" {
        let input = harness.context("Supply the native Harness model settings")?;
        let endpoint = endpoint(environment).context("No host-approved Harness endpoint")?;
        let host_key = host_key(environment);
        ensure!(
            harness_selection(&launcher, endpoint, host_key.is_some()) == selection,
            "Backend or endpoint changed since it was reviewed"
        );
        let prepared = prepare_harness(root, &launcher, endpoint, input, host_key, None)?;
        profiles.insert(backend.into(), prepared.profile);
        generated = Some(prepared.directory);
    } else {
        ensure!(harness.is_none(), "Model settings require native Harness");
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
        profiles.insert(
            backend.into(),
            json!({"command":format!("builtin:{backend}"),"args":[],"env":profile_env}),
        );
    }
    let acp = json!({"defaultBackend":backend,"agentHome":root.join("files"),"backends":profiles});
    let mut candidate = super::setup::manifest(root, Some(acp), port, None)?;
    candidate["privateWorkspace"]["configurationEditor"] = true.into();
    crate::gateway::Gateway::load(candidate.clone(), environment)?;
    Ok(Completion {
        manifest: candidate,
        generated,
    })
}

/// Stopped-host equivalent uses the same fixed destination and model schema.
/// The CLI never accepts a raw key argument: only the explicitly selected
/// host HARNESS_API_KEY reference, or no credential.
pub(super) fn complete_host_harness(
    root: &Path,
    port: u16,
    raw: &Value,
    protocol: &str,
    model: &str,
    use_host_key: bool,
    environment: &BTreeMap<String, String>,
) -> Result<Completion> {
    let kind = match protocol {
        "openai-compat" => ProviderKind::OpenAiCompat,
        "openai-responses" => ProviderKind::OpenAiResponses,
        _ => anyhow::bail!("Unsupported provider protocol"),
    };
    let nonce = Uuid::new_v4();
    let launcher = find("soulsteads", environment, nonce)
        .context("Native Harness is not installed at a trusted location")?;
    let endpoint = endpoint(environment)
        .context("Set an explicit safe HARNESS_BASE_URL in the host environment")?;
    let identity = harness_selection(&launcher, endpoint, host_key(environment).is_some());
    let input = HarnessInput {
        kind,
        model: model.to_owned(),
        authentication: if use_host_key {
            Authentication::Host
        } else {
            Authentication::None
        },
        api_key: None,
    };
    complete(
        root,
        port,
        raw,
        "soulsteads",
        &identity,
        Some(input),
        environment,
        nonce,
    )
}
