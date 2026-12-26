//! Fixed, first-owner-generated native Harness profile. The model destination
//! comes from an explicit host grant; the generated TOML never holds a key.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) const FIELD: &str = "workspaceHarnessGenerated";
pub(crate) const KEY_ENV: &str = "HARNESS_API_KEY";
pub(crate) const ENDPOINT_ENV: &str = "HARNESS_BASE_URL";
const CONFIG: &str = "agent.toml";
const MAX_CONFIG: usize = 8192;

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
pub enum ProviderKind {
    #[serde(rename = "openai-compat")]
    OpenAiCompat,
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
}
impl ProviderKind {
    fn name(self) -> &'static str {
        match self {
            Self::OpenAiCompat => "openai-compat",
            Self::OpenAiResponses => "openai-responses",
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Generated {
    endpoint: String,
    model: String,
    kind: ProviderKind,
    credential: bool,
    config_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replacement: Option<Replacement>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Replacement {
    pub(crate) previous_conversation: Option<uuid::Uuid>,
}

pub(crate) fn valid_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 4096
        && !value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace() || matches!(ch, '{' | '}'))
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn validate_fields(
    endpoint: &str,
    model: &str,
    kind: ProviderKind,
    credential: bool,
) -> Result<()> {
    ensure!(
        super::harness_provider::valid_endpoint(endpoint),
        "Host-approved Harness endpoint is unavailable or invalid"
    );
    super::session_defaults::SessionDefaults::read(&json!({"sessionDefaults":{"model":model}}))?;
    ensure!(
        kind != ProviderKind::OpenAiResponses || credential,
        "Responses requires an explicit credential"
    );
    Ok(())
}

fn config_bytes(
    endpoint: &str,
    model: &str,
    kind: ProviderKind,
    credential: bool,
    workspace: &Path,
) -> Result<Vec<u8>> {
    validate_fields(endpoint, model, kind, credential)?;
    let workspace = workspace
        .to_str()
        .context("Agent working directory must be UTF-8")?;
    ensure!(
        !workspace.chars().any(char::is_control) && !workspace.contains("{env:"),
        "Invalid generated agent directory"
    );
    // Fixed TOML field names; JSON basic-string escaping is compatible with
    // TOML for these bounded strings. Parse back and compare exact typed
    // values before publishing rather than enabling a new dependency feature.
    let quoted = |value: &str| serde_json::to_string(value);
    let mut text = format!(
        "[agent]\nid = \"local\"\n\n[provider]\nkind = {}\nbase_url = {}\nmodel = {}\n",
        quoted(kind.name())?,
        quoted(endpoint)?,
        quoted(model)?
    );
    if credential {
        text.push_str(&format!("api_key_env = {}\n", quoted(KEY_ENV)?));
    }
    text.push_str(&format!(
        "\n[grants]\nworkspace = {}\ntools = []\n",
        quoted(workspace)?
    ));
    let decoded: toml::Value = toml::from_str(&text)
        .map_err(|_| anyhow::anyhow!("Generated native profile could not be validated"))?;
    let document = serde_json::to_value(decoded)?;
    let mut expected = json!({"agent":{"id":"local"},"provider":{"kind":kind.name(),"base_url":endpoint,"model":model},"grants":{"workspace":workspace,"tools":[]}});
    if credential {
        expected["provider"]["api_key_env"] = KEY_ENV.into();
    }
    ensure!(
        document == expected,
        "Generated native profile failed exact schema validation"
    );
    // No MCP, command, plugin, linked profile or tools. Ordinary chat only.
    Ok(text.into_bytes())
}

#[cfg(unix)]
pub(crate) struct Prepared {
    pub(crate) profile: Value,
    // On a definite pre-publication failure the isolated directory is deleted.
    // Once a manifest write begins keep it even if its outcome is uncertain.
    pub(crate) directory: tempfile::TempDir,
}

#[cfg(unix)]
pub(crate) fn prepare(
    root: &Path,
    executable: &Path,
    search: &str,
    endpoint: &str,
    model: &str,
    kind: ProviderKind,
    key: Option<&str>,
    replacement: Option<Replacement>,
) -> Result<Prepared> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let workspace = root.join("files");
    crate::workspace::validate_private_directory(root)?;
    crate::workspace::validate_private_directory(&workspace)?;
    let credential = key.is_some();
    let bytes = config_bytes(endpoint, model, kind, credential, &workspace)?;
    let marker = Generated {
        endpoint: endpoint.into(),
        model: model.into(),
        kind,
        credential,
        config_sha256: digest(&bytes),
        replacement,
    };
    let directory = tempfile::Builder::new()
        .prefix("harness-profile-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(root)?;
    crate::workspace::validate_private_directory(directory.path())?;
    let home = directory.path().join("home");
    fs::DirBuilder::new().mode(0o700).create(&home)?;
    crate::workspace::validate_private_directory(&home)?;
    let disk = crate::private_journal::Disk::open(directory.path(), CONFIG, MAX_CONFIG)?;
    disk.write(&bytes, true)?;
    disk.confirm_pending_publication()?;
    ensure!(
        disk.read()?.as_deref() == Some(bytes.as_slice()),
        "Generated native profile publication could not be confirmed"
    );
    // Only a fixed key name may be bound. Raw browser keys are in the private
    // gateway manifest, never TOML, API responses or process argv.
    let mut env = serde_json::Map::from_iter([("PATH".into(), json!(search))]);
    if let Some(key) = key {
        env.insert(KEY_ENV.into(), json!(key));
    }
    let profile = json!({"command":executable,"args":["--config",directory.path().join(CONFIG),"--home",home,"acp"],
        "agentHome":workspace,"env":env,"sessionDefaults":{"model":model}, "workspaceHarnessGenerated":marker});
    Ok(Prepared { profile, directory })
}

impl Generated {
    pub(crate) fn read(profile: &Value) -> Result<Option<Self>> {
        let Some(marker) = profile.get(FIELD) else {
            return Ok(None);
        };
        #[cfg(not(unix))]
        {
            let _ = marker;
            anyhow::bail!(
                "Generated native Harness profiles are supported on Linux and macOS only"
            );
        }
        #[cfg(unix)]
        {
            let marker: Self = serde_json::from_value(marker.clone())
                .map_err(|_| anyhow::anyhow!("Invalid generated native Harness profile"))?;
            validate_fields(
                &marker.endpoint,
                &marker.model,
                marker.kind,
                marker.credential,
            )?;
            ensure!(
                profile.get("workspaceHarnessProvider").is_none(),
                "Generated native profile cannot be combined with host preset catalog"
            );
            let command = profile["command"]
                .as_str()
                .map(Path::new)
                .context("Generated native launch needs an executable")?;
            ensure!(
                command.is_absolute()
                    && command.file_name().and_then(|name| name.to_str())
                        == Some("soulsteads-harness"),
                "Generated native launch identity changed"
            );
            use std::os::unix::fs::MetadataExt;
            crate::workspace::validate_private_ancestry(command)?;
            let metadata = fs::symlink_metadata(command)?;
            // SAFETY: geteuid has no preconditions.
            let uid = unsafe { libc::geteuid() };
            ensure!(
                command.canonicalize().ok().as_deref() == Some(command)
                    && metadata.is_file()
                    && (metadata.uid() == 0 || metadata.uid() == uid)
                    && metadata.mode() & 0o022 == 0,
                "Generated native executable is no longer trusted"
            );
            let args = profile["args"]
                .as_array()
                .context("Generated native launch needs explicit args")?;
            ensure!(
                args.len() == 5 && args[0] == "--config" && args[2] == "--home" && args[4] == "acp",
                "Generated native launch arguments changed"
            );
            let config = PathBuf::from(args[1].as_str().context("Generated config path required")?);
            let home = PathBuf::from(args[3].as_str().context("Generated home path required")?);
            let directory = config
                .parent()
                .context("Generated config directory required")?;
            let root = directory
                .parent()
                .context("Generated Workspace root required")?;
            let workspace = root.join("files");
            ensure!(
                config == directory.join(CONFIG)
                    && home == directory.join("home")
                    && profile["agentHome"].as_str().map(Path::new) == Some(workspace.as_path())
                    && directory
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with("harness-profile-")),
                "Generated native profile directory binding changed"
            );
            for path in [root, directory, &home, &workspace] {
                crate::workspace::validate_private_directory(path)?;
            }
            let expected = config_bytes(
                &marker.endpoint,
                &marker.model,
                marker.kind,
                marker.credential,
                &workspace,
            )?;
            let actual =
                crate::private_journal::Disk::read_snapshot(directory, CONFIG, MAX_CONFIG)?
                    .context("Generated native profile is missing")?;
            ensure!(
                actual == expected && digest(&expected) == marker.config_sha256,
                "Generated native profile changed; use a separate reviewed profile"
            );
            let defaults = super::session_defaults::SessionDefaults::read(profile)?;
            ensure!(
                defaults.model.as_deref() == Some(marker.model.as_str())
                    && defaults.reasoning_effort.is_none(),
                "Generated native model defaults changed"
            );
            let env = profile["env"]
                .as_object()
                .context("Generated native launch environment required")?;
            ensure!(
                env.len() == 1 + usize::from(marker.credential)
                    && env
                        .get("PATH")
                        .and_then(Value::as_str)
                        .is_some_and(|path| !path.is_empty())
                    && if marker.credential {
                        env.get(KEY_ENV)
                            .and_then(Value::as_str)
                            .is_some_and(valid_key)
                    } else {
                        !env.contains_key(KEY_ENV)
                    },
                "Generated native credential binding is unavailable or changed"
            );
            Ok(Some(marker))
        }
    }
    pub(crate) fn view(&self) -> Value {
        json!({"endpoint":self.endpoint,"model":self.model,"kind":self.kind,"credentialConfigured":self.credential})
    }
    pub(crate) fn endpoint(&self) -> &str {
        &self.endpoint
    }
    pub(crate) fn binding_key(profile: &Value) -> Result<Option<String>> {
        let Some(marker) = Self::read(profile)? else {
            return Ok(None);
        };
        Ok(Some(digest(&serde_json::to_vec(&json!([
            profile["command"],
            profile["args"],
            marker.config_sha256
        ]))?)))
    }
    pub(crate) fn replacement_blocks(
        profile: &Value,
        conversation: Option<uuid::Uuid>,
    ) -> Result<bool> {
        Ok(Self::read(profile)?
            .and_then(|marker| marker.replacement)
            .is_some_and(|replacement| {
                conversation.is_none() || conversation == replacement.previous_conversation
            }))
    }
    pub(crate) fn identity_suffix(profile: &Value) -> Result<String> {
        Ok(Self::read(profile)?
            .map(|marker| format!(";harness-generated-sha256:{}", marker.config_sha256))
            .unwrap_or_default())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    #[test]
    fn generated_profile_is_private_exact_and_has_no_credentials_in_toml() {
        let temporary = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let files = root.join("files");
        fs::DirBuilder::new().mode(0o700).create(files).unwrap();
        let executable = root.join("soulsteads-harness");
        fs::write(&executable, b"fixture only").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let key = "synthetic-unit-key";
        let prepared = prepare(
            &root,
            &executable,
            "/usr/bin",
            "http://127.0.0.1:1234/v1",
            "fixture-model",
            ProviderKind::OpenAiCompat,
            Some(key),
            None,
        )
        .unwrap();
        assert_eq!(
            prepared
                .directory
                .path()
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let config = prepared.directory.path().join(CONFIG);
        let bytes = fs::read(&config).unwrap();
        assert_eq!(
            config.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!String::from_utf8_lossy(&bytes).contains(key));
        let view = Generated::read(&prepared.profile).unwrap().unwrap().view();
        assert_eq!(view["model"], "fixture-model");
        assert!(!view.to_string().contains(key));
        fs::write(&config, [bytes.as_slice(), b"\n# changed\n"].concat()).unwrap();
        assert!(Generated::read(&prepared.profile).is_err());
        assert!(
            config_bytes(
                "http://example.invalid/v1",
                "fixture-model",
                ProviderKind::OpenAiCompat,
                false,
                &root.join("files")
            )
            .is_err()
        );
        assert!(
            config_bytes(
                "http://127.0.0.1:1234/v1",
                "bad model",
                ProviderKind::OpenAiCompat,
                false,
                &root.join("files")
            )
            .is_err()
        );
        assert!(
            config_bytes(
                "https://example.invalid/v1",
                "fixture-model",
                ProviderKind::OpenAiResponses,
                false,
                &root.join("files")
            )
            .is_err()
        );
    }
}
