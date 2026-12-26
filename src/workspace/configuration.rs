//! Host-enrolled gateway configuration. Only typed, non-secret edits are exposed.
use super::{Config, configuration_fields, connector_enrollment::{Authentication, Enrollment, Grant, Probe}, directory_choices, validate_private_directory};
use crate::{
    backend::{Transport, harness_provider::Catalog, session_defaults::SessionDefaults},
    gateway::{Agent, Gateway, PLATFORMS},
    private_journal::Disk,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, sync::Mutex};
use uuid::Uuid;

const LIMIT: usize = 1024 * 1024;
const BACKENDS: &[(&str, &str)] = &[
    ("opencode", "OpenCode"),
    ("codex", "Codex"),
    ("claude", "Claude Code"),
    ("pi", "Pi"),
    ("copilot", "GitHub Copilot"),
    ("soulsteads", "Soulsteads Harness"),
];

struct PendingModelProfile {
    // Private in-memory rollback snapshot; never exposed in API or logs.
    original: Vec<u8>,
    original_revision: String,
    staged_revision: String,
}

pub struct ConfigurationEditor {
    disk: Mutex<Disk>,
    manifest_root: std::path::PathBuf,
    setup_completion_revision: Mutex<Option<String>>,
    setup_selection_nonce: Mutex<Uuid>,
    generated_model_scope: Option<Value>,
    model_replacement: Mutex<Option<PendingModelProfile>>,
    model_replacement_nonce: Mutex<Uuid>,
    owner: String,
    origin: String,
    setup_only: bool,
    credential_setup: Enrollment,
    credential_grants: BTreeMap<(String, String), Grant>,
    credential_authentication: Mutex<BTreeMap<(String, String), (String, Authentication)>>,
    credential_slots: tokio::sync::Semaphore,
    telegram_live_apply: bool,
    telegram_credential_write: bool,
    agents: Vec<String>,
    directory_choices: directory_choices::Catalog,
    harness_provider_scopes: BTreeMap<String, Value>,
    environment: BTreeMap<String, String>,
    nonce: Uuid,
    started: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Change {
    Connector {
        revision: String,
        agent: String,
        connector: String,
        values: Map<String, Value>,
    },
    Backend {
        revision: String,
        agent: String,
        backend: String,
    },
    AgentCooldown {
        revision: String,
        agent: String,
        seconds: Value,
    },
    AgentDirectory {
        revision: String,
        agent: String,
        choice: String,
        #[serde(default)]
        confirmed: bool,
    },
    BackendProfile {
        revision: String,
        agent: String,
        backend: String,
        values: Map<String, Value>,
    },
    HarnessProvider {
        revision: String,
        agent: String,
        preset: String,
    },
    AgentNetwork {
        revision: String,
        network: super::NetworkConfig,
    },
}

#[derive(Debug)]
pub(super) enum Failure {
    Unavailable,
    Changed,
    UnknownAgent,
    InvalidField,
    AttachmentRange(&'static str),
    CooldownField(&'static str),
    InvalidGateway,
    InvalidBackend,
}

impl ConfigurationEditor {
    pub fn validate_manifest_path(path: &Path) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let parent = path
            .parent()
            .context("Gateway manifest path has no directory")?;
        validate_private_directory(parent)?;
        let metadata = std::fs::symlink_metadata(path)?;
        // SAFETY: geteuid has no preconditions.
        ensure!(
            metadata.is_file()
                && metadata.nlink() == 1
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o777 == 0o600
                && metadata.len() <= LIMIT as u64,
            "The configuration editor needs a regular owner-only manifest (0600, up to 1 MiB)"
        );
        Ok(())
    }

    /// Read only the saved connector setup metadata for a locally owned gateway.
    /// Never acquires the editor writer lock, creates clients, or returns secrets.
    pub fn inspect_connectors(path: &Path, environment: BTreeMap<String, String>) -> Result<Value> {
        Self::inspect_saved(path, environment, false).map(|(view, _)| view)
    }

    /// Saved first-run readiness only. Backend launcher availability is not
    /// provider authentication, and preset IDs never expose endpoint URLs.
    pub fn inspect_setup(path: &Path, environment: BTreeMap<String, String>) -> Result<Value> {
        Self::inspect_saved(path, environment, true).map(|(view, _)| view)
    }

    /// Host-only snapshot for multi-prompt setup; keep the digest local, never
    /// print it or expose it through the HTTP API.
    pub fn inspect_setup_revision(path: &Path, environment: BTreeMap<String, String>) -> Result<(Value, [u8; 32])> {
        Self::inspect_saved(path, environment, true)
    }

    fn inspect_saved(path: &Path, environment: BTreeMap<String, String>, setup: bool) -> Result<(Value, [u8; 32])> {
        Self::validate_manifest_path(path)?;
        let parent = path
            .parent()
            .context("Gateway manifest path has no directory")?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Gateway manifest needs a UTF-8 filename")?;
        let bytes =
            Disk::read_snapshot(parent, name, LIMIT)?.context("Gateway manifest is missing")?;
        let raw = crate::settings::parse_object(std::str::from_utf8(&bytes)?)
            .map_err(|_| anyhow::anyhow!("Invalid gateway manifest"))?;
        let cwd = std::env::current_dir()?;
        let environment = crate::config::settings_environment(&cwd, environment)?;
        let gateway = Gateway::load(raw.clone(), &environment)
            .map_err(|_| anyhow::anyhow!("Invalid gateway manifest; run --check-config"))?;
        let generated_model_replacement = setup && generated_model_replacement_scope(
            &raw, &gateway, &raw["agents"][0]["config"]["acp"]["backends"]["soulsteads"],
        ).is_some();
        let workspace = gateway
            .workspace
            .context("Private Workspace is not configured")?;
        let agents: Vec<_> = gateway.agents.into_iter().filter(|agent| workspace.includes(&agent.id))
            .filter_map(|agent| {
                let row = raw["agents"].as_array()?.iter().find(|row| row["id"].as_str() == Some(&agent.id))?;
                let cards = configuration_fields::connector_cards(&row["config"], &agent.config);
                let connectors: Vec<_> = cards.as_array()?.iter().map(|card| {
                    let enabled = agent.config[card["id"].as_str().unwrap_or_default()]["enabled"] == true;
                    let mut result = json!({"id":card["id"],"enabledInConfig":enabled,"setupGuidance":card["setupGuidance"],"connectionVerified":false});
                    for key in ["unavailable", "credentialConfigured", "credentialRequirements", "setupConfigured", "setupRequirements", "usesPairing", "liveStatus"] {
                        if let Some(value) = card.get(key) { result[key] = value.clone(); }
                    }
                    if setup {
                        let limits: Vec<_> = card["fields"].as_array().into_iter().flatten()
                            .filter(|field| field["kind"] == "number" && field.get("max").is_some())
                            .cloned().collect();
                        if !limits.is_empty() { result["attachmentLimits"] = json!(limits); }
                    }
                    result
                }).collect();
                let mut result = json!({"id":agent.id,"connectors":connectors});
                if setup {
                    let selected = agent.config["acp"]["defaultBackend"].as_str()
                        .filter(|id| BACKENDS.iter().any(|(candidate, _)| candidate == id));
                    let backends: Vec<_> = BACKENDS.iter().map(|(id, _)| {
                        let raw_acp = &row["config"]["acp"];
                        let profile = raw_acp["backends"].get(*id)
                            .or_else(|| (*id == "opencode").then_some(raw_acp));
                        let defaults = profile.and_then(|profile| SessionDefaults::read(profile).ok())
                            .unwrap_or_default();
                        let mut info = json!({"id":id,"launcherAvailable":valid_backend(&agent.config,id,&environment).is_ok(),
                            "sessionDefaults":defaults});
                        if *id == "soulsteads" {
                            if let Ok(Some(generated)) = crate::backend::harness_generated::Generated::read(
                                &agent.config["acp"]["backends"]["soulsteads"]) {
                                let view = generated.view();
                                // CLI status retains its write-only/private destination contract.
                                // Model/protocol and key presence are safe; no endpoint URL or key.
                                info["generatedNativeProfile"] = json!({"model":view["model"],"kind":view["kind"],
                                    "credentialConfigured":view["credentialConfigured"],"endpointPinned":true});
                                // An offline readback never claims a successful model reply.
                                info["generatedModelConfigured"] = true.into();
                            }
                            if let Some(catalog) = profile.and_then(|profile| Catalog::read(profile).ok().flatten()) {
                                info["endpointPresets"] = catalog.view();
                            }
                        }
                        info
                    }).collect();
                    result["defaultBackend"] = json!(selected);
                    result["messageCooldown"] = configuration_fields::cooldown_view(&row["config"], &agent.config);
                    result["backends"] = json!(backends);
                    if let Some(choices) = workspace.directory_choices.get(&agent.id) {
                        let selected = agent.config["acp"]["agentHome"].as_str()
                            .and_then(|current| directory_choices::selection(choices, current));
                        let choices: Vec<_> = choices.iter().map(|(id, choice)| {
                            let (kind, available) = choice.inspect().map_or(("unavailable", false),
                                |(detected, usable)| (detected.kind, usable));
                            json!({"id":id,"type":kind,"available":available})
                        }).collect();
                        result["directory"] = json!({"selected":selected,"choices":choices});
                    }
                }
                Some(result)
            }).collect();
        let mut result = json!({"source":"saved_manifest","setupOnly":workspace.setup_only(),"connectionVerified":false,"liveApplySupported":false,"agents":agents});
        if setup {
            result["generatedModelReplacementSupported"] = generated_model_replacement.into();
        }
        Ok((result, setup_revision(&bytes, &environment)))
    }

    /// The optional live CLI view uses the same enrolled owner API as
    /// Workspace. It never probes providers, emits credentials or sends a
    /// second person's session cookie. Without an access key, inspect remains
    /// a strictly offline saved-manifest view.
    pub async fn inspect_live_connectors(
        path: &Path,
        environment: BTreeMap<String, String>,
        access_key: &str,
    ) -> Result<Value> {
        Self::validate_manifest_path(path)?;
        ensure!(
            !access_key.trim().is_empty() && access_key.len() <= 4096,
            "Expected Workspace access key on private input"
        );
        let parent = path.parent().context("Missing manifest directory")?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid manifest filename")?;
        let bytes =
            Disk::read_snapshot(parent, name, LIMIT)?.context("Gateway manifest is missing")?;
        let raw = crate::settings::parse_object(std::str::from_utf8(&bytes)?)
            .map_err(|_| anyhow::anyhow!("Invalid gateway manifest"))?;
        let mut saved = Self::inspect_connectors(path, environment.clone())?;
        let env = crate::config::settings_environment(&std::env::current_dir()?, environment)?;
        let gateway =
            Gateway::load(raw, &env).map_err(|_| anyhow::anyhow!("Invalid gateway manifest"))?;
        let workspace = gateway
            .workspace
            .context("Private Workspace is not configured")?;
        ensure!(
            workspace.configuration_editor_enabled()?,
            "Live connector status requires the authenticated loopback Configuration editor"
        );
        ensure!(
            Disk::read_snapshot(parent, name, LIMIT)?.as_deref() == Some(bytes.as_slice()),
            "Gateway manifest changed; reload and retry"
        );
        let origin = &workspace.origin;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(10))
            .build()?;
        let login = client
            .post(format!("{origin}/login"))
            .header("origin", origin)
            .form(&[("access_key", access_key)])
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("Cannot reach authenticated local Workspace"))?;
        ensure!(
            login.status() == reqwest::StatusCode::SEE_OTHER,
            "Workspace sign-in failed"
        );
        let cookie = login
            .headers()
            .get("set-cookie")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .filter(|v| v.contains('='))
            .context("Workspace sign-in returned no session")?
            .to_owned();
        let result = async {
            let response = client.get(format!("{origin}/api/configuration")).header("cookie",&cookie)
                .send().await.map_err(|_|anyhow::anyhow!("Cannot read running connector status"))?;
            ensure!(response.status().is_success(),"Running connector status unavailable");
            let live: Value = response.json().await.map_err(|_|anyhow::anyhow!("Invalid connector status"))?;
            ensure!(Disk::read_snapshot(parent,name,LIMIT)?.as_deref()==Some(bytes.as_slice()),"Gateway manifest changed; reload and retry");
            for agent in saved["agents"].as_array_mut().into_iter().flatten() {
                let Some(row)=live["agents"].as_array().into_iter().flatten().find(|row|row["id"]==agent["id"]) else { continue; };
                for connector in agent["connectors"].as_array_mut().into_iter().flatten() {
                    let Some(other)=row["connectors"].as_array().into_iter().flatten().find(|other|other["id"]==connector["id"]) else { continue; };
                    let source=&other["liveStatus"];
                    let state=source["state"].as_str().filter(|state| ["starting","connected","reconnecting","degraded","awaiting_connection","stopped","not_running","unknown","unverified","workspace_available"].contains(state)).unwrap_or("unknown");
                    let verified=matches!(state,"connected"|"workspace_available") && source["connectionVerified"]==true;
                    connector["connectionVerified"]=json!(verified);
                    connector["liveStatus"]=json!({"state":state,"connectionVerified":verified,"ageSeconds":source["ageSeconds"].as_u64()});
                }
            }
            saved["source"]=json!("saved_manifest_and_running_workspace");
            if let Some(root)=saved.as_object_mut() { root.remove("connectionVerified"); }
            saved["liveStatusAvailable"]=json!(true);
            Ok(saved)
        }.await;
        let _ = client
            .post(format!("{origin}/logout"))
            .header("cookie", &cookie)
            .header("origin", origin)
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await;
        result
    }

    /// Probe the saved credential for one locally owned Workspace agent.
    /// No new credential is accepted and the manifest is never modified.
    pub async fn test_saved_telegram(
        path: &Path,
        environment: BTreeMap<String, String>,
        agent: &str,
    ) -> Result<crate::connectors::http::TelegramReadiness> {
        Self::validate_manifest_path(path)?;
        let parent = path
            .parent()
            .context("Gateway manifest path has no directory")?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid manifest filename")?;
        let bytes =
            Disk::read_snapshot(parent, name, LIMIT)?.context("Gateway manifest is missing")?;
        let raw = crate::settings::parse_object(std::str::from_utf8(&bytes)?)
            .map_err(|_| anyhow::anyhow!("Invalid gateway manifest"))?;
        let environment =
            crate::config::settings_environment(&std::env::current_dir()?, environment)?;
        let gateway = Gateway::load(raw, &environment)
            .map_err(|_| anyhow::anyhow!("Invalid gateway manifest; run --check-config"))?;
        let workspace = gateway
            .workspace
            .as_ref()
            .context("Private Workspace is not configured")?;
        ensure!(workspace.includes(agent), "Agent is not in this Workspace");
        let config = gateway
            .agents
            .iter()
            .find(|entry| entry.id == agent)
            .context("Unknown Workspace agent")?;
        let status = crate::connectors::http::test_telegram_readiness(crate::config::string(
            &config.config["telegram"],
            "token",
        ))
        .await;
        // The result describes one snapshot, not newer configuration.
        ensure!(
            Disk::read_snapshot(parent, name, LIMIT)?.as_deref() == Some(bytes.as_slice()),
            "Gateway manifest changed during test. Reload and retry."
        );
        Ok(status)
    }

    pub(super) fn telegram_probe_token(
        &self,
        agent: &str,
        expected: &str,
    ) -> std::result::Result<String, Failure> {
        let disk = self.disk.lock().map_err(|_| Failure::Unavailable)?;
        let (bytes, raw) = self.read(&disk)?;
        if revision(self.nonce, &bytes) != expected {
            return Err(Failure::Changed);
        }
        if !self.agents.iter().any(|id| id == agent) {
            return Err(Failure::UnknownAgent);
        }
        let gateway = Gateway::load(raw, &self.environment).map_err(|_| Failure::InvalidGateway)?;
        let config = gateway
            .agents
            .iter()
            .find(|entry| entry.id == agent)
            .ok_or(Failure::UnknownAgent)?;
        Ok(crate::config::string(&config.config["telegram"], "token").to_owned())
    }

    /// CLI uses precisely the same signed-in owner API as the browser. Never
    /// opens the writer lock, accepts a provider URL, or sends a token in argv.
    pub async fn apply_saved_telegram_cli(
        path: &Path,
        environment: BTreeMap<String, String>,
        agent: &str,
        access_key: &str,
    ) -> Result<Value> {
        Self::telegram_cli_operation(path, environment, agent, access_key, None).await
    }
    pub async fn rotate_telegram_cli(
        path: &Path,
        environment: BTreeMap<String, String>,
        agent: &str,
        access_key: &str,
        token: &str,
    ) -> Result<Value> {
        ensure!(
            crate::connectors::http::valid_telegram_token(token),
            "Invalid replacement Telegram token"
        );
        Self::telegram_cli_operation(path, environment, agent, access_key, Some(token)).await
    }
    async fn telegram_cli_operation(
        path: &Path,
        environment: BTreeMap<String, String>,
        agent: &str,
        access_key: &str,
        replacement: Option<&str>,
    ) -> Result<Value> {
        Self::validate_manifest_path(path)?;
        let parent = path.parent().context("Missing manifest directory")?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid manifest name")?;
        let bytes =
            Disk::read_snapshot(parent, name, LIMIT)?.context("Gateway manifest is missing")?;
        let raw = crate::settings::parse_object(std::str::from_utf8(&bytes)?)
            .map_err(|_| anyhow::anyhow!("Invalid gateway manifest"))?;
        let environment =
            crate::config::settings_environment(&std::env::current_dir()?, environment)?;
        let gateway = Gateway::load(raw, &environment)
            .map_err(|_| anyhow::anyhow!("Invalid gateway manifest; run --check-config"))?;
        let workspace = gateway
            .workspace
            .context("Private Workspace is not configured")?;
        ensure!(
            workspace.telegram_live_apply_enabled()? && workspace.includes(agent),
            "Live Telegram apply is not enrolled for this agent"
        );
        ensure!(
            replacement.is_none() || workspace.telegram_credential_write_enabled()?,
            "Telegram credential rotation is not enrolled for this Workspace"
        );
        ensure!(
            !access_key.trim().is_empty() && access_key.len() <= 4096,
            "Expected Workspace access key on private input"
        );
        let origin = &workspace.origin;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(90))
            .build()?;
        let login = client
            .post(format!("{origin}/login"))
            .header("origin", origin)
            .form(&[("access_key", access_key)])
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("Cannot reach the authenticated local Workspace"))?;
        ensure!(
            login.status() == reqwest::StatusCode::SEE_OTHER,
            "Workspace sign-in failed"
        );
        let cookie = login
            .headers()
            .get("set-cookie")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .filter(|v| v.contains('='))
            .context("Workspace sign-in returned no session")?
            .to_owned();
        let outcome = async {
            let response = client
                .get(format!("{origin}/api/configuration"))
                .header("cookie", &cookie)
                .send()
                .await
                .map_err(|_| anyhow::anyhow!("Cannot read live configuration"))?;
            ensure!(
                response.status().is_success(),
                "Could not read live configuration"
            );
            let state: Value = response
                .json()
                .await
                .map_err(|_| anyhow::anyhow!("Invalid configuration status"))?;
            ensure!(
                state["agents"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|row| row["id"].as_str() == Some(agent)
                        && row.get("telegramLiveApply").is_some()
                        && (replacement.is_none() || row["telegramCredentialWriteAllowed"] == true)),
                "No running Telegram live apply binding for this agent"
            );
            let revision = state["revision"]
                .as_str()
                .context("Invalid configuration revision")?;
            let (route,body)=if let Some(token)=replacement {
                ("rotate-telegram",json!({"agent":agent,"revision":revision,"token":token}))
            } else {
                ("apply-telegram",json!({"agent":agent,"revision":revision}))
            };
            let response = client
                .post(format!("{origin}/api/configuration/{route}"))
                .header("cookie", &cookie)
                .header("origin", origin)
                .json(&body)
                .send()
                .await
                .map_err(|_| {
                    anyhow::anyhow!(
                        "Live apply outcome unconfirmed; check Workspace status before retrying"
                    )
                })?;
            ensure!(
                response.status().is_success(),
                "Live apply refused; check saved configuration and enrollment"
            );
            let value: Value = response
                .json()
                .await
                .map_err(|_| anyhow::anyhow!("Live apply outcome unavailable"))?;
            // Do not return remote raw text or any unexpected response fields.
            let outcome = value["outcome"]
                .as_str()
                .filter(|value| {
                    [
                        "busy",
                        "stale",
                        "unsupported",
                        "candidate_unverified",
                        "deferred",
                        "starting",
                        "persistence_failed",
                        "persistence_uncertain",
                        "unavailable",
                    ]
                    .contains(value)
                })
                .context("Unknown live apply outcome")?;
            Ok(json!({"outcome":outcome,"connection":{
                "pending":value["connection"]["pending"].as_bool().unwrap_or(true),
                "retiring":value["connection"]["retiring"].as_bool().unwrap_or(false),
                "pollingVerified":value["connection"]["pollingVerified"].as_bool().unwrap_or(false),
                "degraded":value["connection"]["degraded"].as_bool().unwrap_or(false),
                "credentialWriteUncertain":value["connection"]["credentialWriteUncertain"].as_bool().unwrap_or(false)
            }}))
        }
        .await;
        // This is the CLI-created session only, not the user's browser session.
        let _ = client
            .post(format!("{origin}/logout"))
            .header("cookie", &cookie)
            .header("origin", origin)
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await;
        outcome
    }

    // Never generalize an existing read-only editor into credential authority.
    // The owner may apply a token already saved by the host, but no API input
    // can write the token or change the running admission policy.
    pub(super) fn telegram_apply_candidate(
        &self,
        agent: &str,
        expected: &str,
        runtime_policy: &Value,
    ) -> std::result::Result<String, Failure> {
        if !self.telegram_live_apply {
            return Err(Failure::Unavailable);
        }
        let disk = self.disk.lock().map_err(|_| Failure::Unavailable)?;
        let (bytes, raw) = self.read(&disk)?;
        if raw["privateWorkspace"]["telegramLiveApply"] != true {
            return Err(Failure::Unavailable);
        }
        if revision(self.nonce, &bytes) != expected {
            return Err(Failure::Changed);
        }
        self.checked_telegram_policy(&raw, agent, runtime_policy)
    }

    fn checked_telegram_policy(
        &self,
        raw: &Value,
        agent: &str,
        runtime_policy: &Value,
    ) -> std::result::Result<String, Failure> {
        if !self.agents.iter().any(|id| id == agent) {
            return Err(Failure::UnknownAgent);
        }
        let gateway =
            Gateway::load(raw.clone(), &self.environment).map_err(|_| Failure::InvalidGateway)?;
        let agent = gateway
            .agents
            .iter()
            .find(|entry| entry.id == agent)
            .ok_or(Failure::UnknownAgent)?;
        let saved = &agent.config["telegram"];
        if saved["enabled"] != true || runtime_policy["enabled"] != true {
            return Err(Failure::InvalidField);
        }
        let mut saved_policy = saved.clone();
        let mut running_policy = runtime_policy.clone();
        saved_policy
            .as_object_mut()
            .ok_or(Failure::InvalidField)?
            .remove("token");
        running_policy
            .as_object_mut()
            .ok_or(Failure::InvalidField)?
            .remove("token");
        if saved_policy != running_policy {
            return Err(Failure::InvalidField);
        }
        Ok(crate::config::string(saved, "token").to_owned())
    }

    fn credential_write_allowed(&self, raw: &Value, agent: &str) -> bool {
        if !self.telegram_credential_write
            || !self.telegram_live_apply
            || raw["privateWorkspace"]["telegramCredentialWrite"] != true
            || raw["privateWorkspace"]["telegramLiveApply"] != true
            || !self.agents.iter().any(|id| id == agent)
            || self
                .environment
                .get("TELEGRAM_BOT_TOKEN")
                .is_some_and(|token| !token.is_empty())
        {
            return false;
        }
        // Never replace a host-managed environment reference or a missing token.
        // Only a previously enrolled inline credential is writable in this slice.
        raw["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["id"].as_str() == Some(agent))
            .is_some_and(|row| {
                row["config"]["telegram"]["enabled"] == true
                    && row["config"]["telegram"]["token"]
                        .as_str()
                        .is_some_and(crate::connectors::http::valid_telegram_token)
            })
    }

    fn rotation_plan(
        &self,
        disk: &Disk,
        agent: &str,
        expected: &str,
        runtime_policy: &Value,
        token: &str,
    ) -> std::result::Result<(Vec<u8>, Vec<u8>), Failure> {
        let (bytes, mut raw) = self.read(disk)?;
        if !self.credential_write_allowed(&raw, agent) {
            return Err(Failure::Unavailable);
        }
        if revision(self.nonce, &bytes) != expected {
            return Err(Failure::Changed);
        }
        if !crate::connectors::http::valid_telegram_token(token) {
            return Err(Failure::InvalidField);
        }
        self.checked_telegram_policy(&raw, agent, runtime_policy)?;
        let row = raw["agents"]
            .as_array_mut()
            .ok_or(Failure::InvalidGateway)?
            .iter_mut()
            .find(|row| row["id"].as_str() == Some(agent))
            .ok_or(Failure::UnknownAgent)?;
        row["config"]["telegram"]["token"] = json!(token);
        if self.checked_telegram_policy(&raw, agent, runtime_policy)? != token {
            return Err(Failure::InvalidField);
        }
        let mut candidate = serde_json::to_vec_pretty(&raw).map_err(|_| Failure::InvalidField)?;
        candidate.push(b'\n');
        if candidate.len() > LIMIT {
            return Err(Failure::InvalidField);
        }
        Ok((bytes, candidate))
    }

    pub(super) fn validate_telegram_rotation(
        &self,
        agent: &str,
        expected: &str,
        policy: &Value,
        token: &str,
    ) -> std::result::Result<(), Failure> {
        let disk = self.disk.lock().map_err(|_| Failure::Unavailable)?;
        self.rotation_plan(&disk, agent, expected, policy, token)
            .map(|_| ())
    }

    /// Called only by the verified idle handoff. Do not overwrite a host
    /// edit or assume a failed fsync means rename did not happen.
    pub(super) fn publish_telegram_rotation(
        &self,
        agent: &str,
        expected: &str,
        policy: &Value,
        token: &str,
    ) -> crate::connectors::http::CredentialPublication {
        use crate::connectors::http::CredentialPublication::*;
        let Ok(disk) = self.disk.lock() else {
            return Unchanged;
        };
        let Ok((before, candidate)) = self.rotation_plan(&disk, agent, expected, policy, token)
        else {
            return Unchanged;
        };
        if disk.read().ok().flatten().as_deref() != Some(before.as_slice()) {
            return Unchanged;
        }
        let _ = disk.write(&candidate, false);
        if disk.confirm_pending_publication().is_err() {
            return Uncertain;
        }
        match disk.read() {
            Ok(Some(actual)) if actual == candidate => Committed,
            Ok(Some(actual)) if actual == before => Unchanged,
            _ => Uncertain,
        }
    }

    pub fn open(
        path: &Path,
        workspace: &Config,
        environment: BTreeMap<String, String>,
        started: &Value,
    ) -> Result<Self> {
        ensure!(
            workspace.configuration_editor_enabled()?,
            "Configuration editor requires the authenticated loopback workspace"
        );
        let parent = path
            .parent()
            .context("Gateway manifest path has no directory")?;
        validate_private_directory(parent)?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Gateway manifest needs a UTF-8 filename")?;
        let disk = Disk::open(parent, name.to_owned(), LIMIT)?;
        let bytes = disk.read()?.context("Gateway manifest is missing")?;
        let raw = crate::settings::parse_object(std::str::from_utf8(&bytes)?)?;
        ensure!(&raw == started, "Gateway manifest changed during startup");
        let nonce = Uuid::new_v4();
        // An active ConfigurationEditor cannot silently gain new provider authority
        // when its host changes enrollment, credentials, or launch settings.
        let mut harness_provider_scopes = BTreeMap::new();
        for row in raw["agents"].as_array().into_iter().flatten() {
            if let Some(id) = row["id"]
                .as_str()
                .filter(|id| workspace.agents.iter().any(|agent| agent.as_str() == *id))
                && row.get("homeLink").is_none_or(Value::is_null)
                && let Some(scope) =
                    Catalog::scope(&row["config"]["acp"]["backends"]["soulsteads"])?
            {
                harness_provider_scopes.insert(id.to_owned(), scope);
            }
        }
        let generated_model_scope=if workspace.agents.len()==1 && workspace.agents[0]=="local"
            && raw["agents"].as_array().is_some_and(|rows|rows.len()==1)
            && raw["agents"][0]["id"]=="local"
            && raw["agents"][0]["config"]["acp"]["backends"]["soulsteads"].get(crate::backend::harness_generated::FIELD).is_some(){
            Some(raw["agents"][0]["config"]["acp"]["backends"]["soulsteads"].clone())
        }else{None};
        let mut credential_grants = BTreeMap::new();
        let checked = Gateway::load(raw.clone(), &environment)?;
        for agent in &checked.agents {
            let Some(enrolled) = workspace.connector_credential_setup.get(&agent.id) else { continue; };
            let Some(row) = raw["agents"].as_array().and_then(|rows| rows.iter().find(|row| row["id"].as_str() == Some(&agent.id))) else { continue; };
            for connector in enrolled {
                if let Some(grant) = Grant::from_config(connector, &row["config"], &agent.config) {
                    credential_grants.insert((agent.id.clone(),connector.clone()),grant);
                }
            }
        }
        Ok(Self {
            disk: Mutex::new(disk),
            manifest_root: parent.to_owned(),
            setup_completion_revision: Mutex::default(),
            setup_selection_nonce: Mutex::new(Uuid::new_v4()),
            generated_model_scope,
            model_replacement: Mutex::default(),
            model_replacement_nonce: Mutex::new(Uuid::new_v4()),
            owner: workspace.owner.clone(),
            origin: workspace.origin.clone(),
            setup_only: workspace.setup_only(),
            credential_setup: workspace.connector_credential_setup.clone(),
            credential_grants,
            credential_authentication: Mutex::default(),
            credential_slots: tokio::sync::Semaphore::new(2),
            telegram_live_apply: workspace.telegram_live_apply_enabled()?,
            telegram_credential_write: workspace.telegram_credential_write_enabled()?,
            agents: workspace.agents.clone(),
            directory_choices: workspace.directory_choices.clone(),
            harness_provider_scopes,
            environment,
            started: revision(nonce, &bytes),
            nonce,
        })
    }

    fn read(&self, disk: &Disk) -> std::result::Result<(Vec<u8>, Value), Failure> {
        disk.confirm_pending_publication()
            .map_err(|_| Failure::Unavailable)?;
        let bytes = disk
            .read()
            .map_err(|_| Failure::Unavailable)?
            .ok_or(Failure::Unavailable)?;
        let raw = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| crate::settings::parse_object(s).ok())
            .ok_or(Failure::Unavailable)?;
        // Host changes to the owner or exposure must not silently expand this live capability.
        let ws = &raw["privateWorkspace"];
        // Only the exact revision staged by this setup-only process may be
        // read back with its future agents list. Never admit any of those
        // agents to the running process, nor accept a host-edited revision.
        let staged_completion = self.setup_only
            && self.setup_completion_revision.lock().map_err(|_| Failure::Unavailable)?
                .as_deref() == Some(revision(self.nonce, &bytes).as_str());
        if ws["owner"].as_str() != Some(&self.owner)
            || ws["origin"].as_str() != Some(&self.origin)
            || ws["browserLogin"] != true
            || ws
                .get("configurationEditor")
                .is_some_and(|enabled| enabled != true)
            || (!staged_completion && ws["agents"] != json!(self.agents))
        {
            return Err(Failure::Unavailable);
        }
        Ok((bytes, raw))
    }

    fn harness_catalog(&self, row: &Value, agent: &Agent) -> Option<Catalog> {
        // Phase one is confined to a dedicated Workspace-only non-linked agent.
        // Connector histories and local-agent collaboration cannot inherit a new endpoint.
        if agent.home_link.is_some()
            || PLATFORMS
                .iter()
                .any(|platform| agent.config[*platform]["enabled"] == true)
            || agent.config["agentMessaging"]["tools"]["enabled"] == true
            || valid_backend(&agent.config, "soulsteads", &self.environment).is_err()
        {
            return None;
        }
        let profile = &row["config"]["acp"]["backends"]["soulsteads"];
        let scope = Catalog::scope(profile).ok()??;
        if self.harness_provider_scopes.get(&agent.id) != Some(&scope) {
            return None;
        }
        Catalog::read(profile).ok()?
    }

    fn directory_scope(&self, raw: &Value, agent: &str) -> Option<&directory_choices::Choices> {
        let approved = self.directory_choices.get(agent)?;
        let current = raw["privateWorkspace"]["directoryChoices"].get(agent)?;
        // A host edit must not grant a running browser any new filesystem choice.
        let current: directory_choices::Choices = serde_json::from_value(current.clone()).ok()?;
        (current == *approved).then_some(approved)
    }

    fn directory_view(&self, raw: &Value, agent: &Agent) -> Option<Value> {
        let choices = self.directory_scope(raw, &agent.id)?;
        let configured = agent.config["acp"]["agentHome"].as_str()?;
        let selected = directory_choices::selection(choices, configured);
        let options: Vec<_> = choices
            .iter()
            .map(|(id, choice)| {
                let (kind, available) = choice.inspect().map_or(
                    ("unavailable", false),
                    |(detected, usable)| (detected.kind, usable),
                );
                json!({"id": id, "type": kind, "available": available})
            })
            .collect();
        Some(json!({"selected": selected, "choices": options}))
    }

    fn credential_grant_for_agent(&self, raw: &Value, effective: &Agent, connector: &str) -> Option<Grant> {
        let agent = effective.id.as_str();
        let current: Enrollment = serde_json::from_value(raw["privateWorkspace"]["connectorCredentialSetup"].clone()).ok()?;
        if current != self.credential_setup {
            return None;
        }
        let enrolled = self.credential_grants.get(&(agent.to_owned(),connector.to_owned()))?;
        let source = raw["agents"].as_array()?.iter().find(|row| row["id"].as_str() == Some(agent))?;
        let grant = Grant::from_config(connector,&source["config"],&effective.config)?;
        (*enrolled == grant).then_some(grant)
    }

    fn credential_grant(&self, raw: &Value, checked: &Gateway, agent: &str, connector: &str) -> Option<Grant> {
        self.credential_grant_for_agent(raw,checked.agents.iter().find(|row| row.id == agent)?,connector)
    }

    fn authentication_for(&self, agent: &str, connector: &str, revision: &str) -> Authentication {
        self.credential_authentication.lock().ok().and_then(|values| {
            values.get(&(agent.to_owned(),connector.to_owned()))
                .filter(|(saved, _)| saved == revision).map(|(_,result)| *result)
        }).unwrap_or(Authentication::NotVerified)
    }

    pub(super) fn credential_enrolled(&self, agent: &str, connector: &str) -> bool {
        self.credential_grants.contains_key(&(agent.to_owned(),connector.to_owned()))
    }

    pub(super) fn credential_slot(&self) -> Option<tokio::sync::SemaphorePermit<'_>> {
        self.credential_slots.try_acquire().ok()
    }

    pub(super) fn stage_connector_credentials(
        &self, agent: &str, connector: &str, expected: &str, values: Map<String,Value>,
    ) -> std::result::Result<Value,Failure> {
        let disk = self.disk.lock().map_err(|_| Failure::Unavailable)?;
        if self.model_replacement_pending(){return Err(Failure::Changed);}
        let (bytes,mut raw) = self.read(&disk)?;
        if revision(self.nonce,&bytes) != expected {
            return Err(Failure::Changed);
        }
        let checked = Gateway::load(raw.clone(),&self.environment).map_err(|_| Failure::InvalidGateway)?;
        let grant = self.credential_grant(&raw,&checked,agent,connector).ok_or(Failure::InvalidField)?;
        let row = raw["agents"].as_array_mut().and_then(|rows| rows.iter_mut().find(|row| row["id"].as_str()==Some(agent))).ok_or(Failure::UnknownAgent)?;
        grant.stage(&mut row["config"],values).map_err(|_| Failure::InvalidField)?;
        let checked = Gateway::load(raw.clone(),&self.environment).map_err(|_| Failure::InvalidGateway)?;
        if disk.read().map_err(|_| Failure::Unavailable)?.as_deref() != Some(bytes.as_slice()) {
            return Err(Failure::Changed);
        }
        let mut saved = serde_json::to_vec_pretty(&raw).map_err(|_| Failure::InvalidField)?;
        saved.push(b'\n');
        let write = disk.write(&saved,false);
        // A failed sync may follow a rename; confirm exact durable publication
        // rather than retrying a credential write on an uncertain outcome.
        disk.confirm_pending_publication().map_err(|_| Failure::Unavailable)?;
        if disk.read().map_err(|_| Failure::Unavailable)?.as_deref() != Some(saved.as_slice()) {
            let _ = write;
            return Err(Failure::Unavailable);
        }
        Ok(self.view(&saved,&raw,checked))
    }

    /// Local host-only authentication check for a saved, disabled connector.
    /// The same bounded identity probe is used by the enrolled browser route.
    pub async fn test_saved_connector(
        path: &Path,
        environment: BTreeMap<String, String>,
        agent: &str,
        connector: &str,
    ) -> Result<Value> {
        Self::validate_manifest_path(path)?;
        let parent = path.parent().context("Missing manifest directory")?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid manifest filename")?;
        let bytes =
            Disk::read_snapshot(parent, name, LIMIT)?.context("Gateway manifest is missing")?;
        let raw = crate::settings::parse_object(std::str::from_utf8(&bytes)?)
            .map_err(|_| anyhow::anyhow!("Invalid gateway manifest"))?;
        let cwd = std::env::current_dir()?;
        let ambient = environment;
        let environment = crate::config::settings_environment(&cwd, ambient.clone())?;
        let checked = Gateway::load(raw.clone(), &environment)
            .map_err(|_| anyhow::anyhow!("Invalid gateway manifest; run --check-config"))?;
        ensure!(
            checked
                .workspace
                .as_ref()
                .is_some_and(|workspace| workspace.includes(agent)),
            "Agent is not in this Workspace"
        );
        let effective = checked
            .agents
            .iter()
            .find(|row| row.id == agent)
            .context("Unknown Workspace agent")?;
        let source = raw["agents"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["id"].as_str() == Some(agent)))
            .context("Unknown Workspace agent")?;
        let grant = Grant::from_host_config(connector,&source["config"],&effective.config)
            .context("Check the disabled connector and its explicit host-reviewed credential destination")?;
        let probe = grant.probe(&effective.config);
        let result = probe.verify().await;
        ensure!(
            Disk::read_snapshot(parent, name, LIMIT)?.as_deref() == Some(bytes.as_slice()),
            "Gateway manifest changed during test. Reload and retry."
        );
        // Host verification can resolve credential/server references from a
        // private project .env outside the manifest. Re-admit that exact
        // effective input as well before reporting a current identity result.
        let latest_environment = crate::config::settings_environment(&cwd, ambient)?;
        let latest = Gateway::load(raw.clone(), &latest_environment).map_err(|_| {
            anyhow::anyhow!("Saved connector credential source changed during test")
        })?;
        let latest_agent = latest
            .agents
            .iter()
            .find(|row| row.id == agent)
            .context("Saved agent changed during test")?;
        let latest_grant =
            Grant::from_host_config(connector, &source["config"], &latest_agent.config)
                .context("Saved connector credential source changed during test")?;
        ensure!(
            latest_grant == grant
                && latest_grant.probe(&latest_agent.config) == probe
                && Disk::read_snapshot(parent, name, LIMIT)?.as_deref() == Some(bytes.as_slice()),
            "Saved connector credential source changed during test. Inspect current setup before retrying."
        );
        Ok(
            json!({"source":"saved_manifest","status":result,"consumerStarted":false,"readyToEnable":result.can_enable()}),
        )
    }

    pub(super) fn connector_probe(&self, agent: &str, connector: &str, expected: &str) -> std::result::Result<Probe, Failure> {
        let disk = self.disk.lock().map_err(|_| Failure::Unavailable)?;
        let (bytes,raw) = self.read(&disk)?;
        if revision(self.nonce,&bytes) != expected {
            return Err(Failure::Changed);
        }
        let checked = Gateway::load(raw.clone(),&self.environment).map_err(|_| Failure::InvalidGateway)?;
        let grant = self.credential_grant(&raw,&checked,agent,connector).ok_or(Failure::InvalidField)?;
        let effective = checked.agents.iter().find(|row| row.id == agent).ok_or(Failure::UnknownAgent)?;
        Ok(grant.probe(&effective.config))
    }

    pub(super) fn record_connector_authentication(
        &self, agent: &str, connector: &str, expected: &str, result: Authentication,
    ) -> std::result::Result<(),Failure> {
        let disk = self.disk.lock().map_err(|_| Failure::Unavailable)?;
        let (bytes,raw) = self.read(&disk)?;
        if revision(self.nonce,&bytes) != expected {
            return Err(Failure::Changed);
        }
        let checked = Gateway::load(raw.clone(),&self.environment).map_err(|_| Failure::InvalidGateway)?;
        self.credential_grant(&raw,&checked,agent,connector).ok_or(Failure::InvalidField)?;
        self.credential_authentication.lock().map_err(|_| Failure::Unavailable)?
            .insert((agent.to_owned(),connector.to_owned()),(expected.to_owned(),result));
        Ok(())
    }

    /// Complete only an unchanged setup-only manifest. Its running listener
    /// remains setup-only with no Bridge bindings, even after durable save.
    pub(super) fn complete_web_setup(
        &self, expected:&str, backend:&str, selection:&str, harness:Option<super::setup_web::HarnessInput>,
    )->std::result::Result<Value,Failure>{
        if !self.setup_only { return Err(Failure::InvalidField); }
        let disk=self.disk.lock().map_err(|_|Failure::Unavailable)?;
        let (bytes,raw)=self.read(&disk)?;
        if revision(self.nonce,&bytes)!=expected { return Err(Failure::Changed); }
        let port=url::Url::parse(&self.origin).ok().and_then(|url|url.port_or_known_default()).ok_or(Failure::InvalidGateway)?;
        let selection_nonce=*self.setup_selection_nonce.lock().map_err(|_|Failure::Unavailable)?;
        let completion=super::setup_web::complete(&self.manifest_root,port,&raw,backend,selection,harness,&self.environment,selection_nonce)
            .map_err(|_|Failure::InvalidField)?;
        let candidate=completion.manifest;
        let checked=Gateway::load(candidate.clone(),&self.environment).map_err(|_|Failure::InvalidGateway)?;
        if disk.read().map_err(|_|Failure::Unavailable)?.as_deref()!=Some(bytes.as_slice()) {
            return Err(Failure::Changed);
        }
        let saved=serde_json::to_vec_pretty(&candidate).map_err(|_|Failure::InvalidField)?;
        // Keep the new profile before manifest publication; a failed fsync
        // can follow a successful rename. Never delete a referenced profile.
        if let Some(generated)=completion.generated { let _ = generated.keep(); }
        let write=disk.write(&saved,false);
        disk.confirm_pending_publication().map_err(|_|Failure::Unavailable)?;
        if disk.read().map_err(|_|Failure::Unavailable)?.as_deref()!=Some(saved.as_slice()){
            let _=write;
            return Err(Failure::Unavailable);
        }
        *self.setup_completion_revision.lock().map_err(|_|Failure::Unavailable)? =
            Some(revision(self.nonce,&saved));
        Ok(self.view(&saved,&candidate,checked))
    }

    /// Discard only a future-agent manifest staged by this exact, still-empty
    /// process. Never edit a running agent or reuse its prior selection token.
    pub(super) fn discard_web_setup(&self, expected:&str)->std::result::Result<Value,Failure>{
        if !self.setup_only{return Err(Failure::InvalidField);}
        let disk=self.disk.lock().map_err(|_|Failure::Unavailable)?;
        let (bytes,_raw)=self.read(&disk)?;
        if revision(self.nonce,&bytes)!=expected{return Err(Failure::Changed);}
        let mut staged=self.setup_completion_revision.lock().map_err(|_|Failure::Unavailable)?;
        if staged.as_deref()!=Some(expected){return Err(Failure::InvalidField);}
        let port=url::Url::parse(&self.origin).ok().and_then(|url|url.port_or_known_default()).ok_or(Failure::InvalidGateway)?;
        let candidate=super::setup::manifest(&self.manifest_root,None,port,None).map_err(|_|Failure::InvalidGateway)?;
        let checked=Gateway::load(candidate.clone(),&self.environment).map_err(|_|Failure::InvalidGateway)?;
        if disk.read().map_err(|_|Failure::Unavailable)?.as_deref()!=Some(bytes.as_slice()){return Err(Failure::Changed);}
        // Rotate even if the subsequent write outcome is uncertain. Old
        // selections must not become valid again when the old manifest returns.
        *self.setup_selection_nonce.lock().map_err(|_|Failure::Unavailable)?=Uuid::new_v4();
        let saved=serde_json::to_vec_pretty(&candidate).map_err(|_|Failure::InvalidField)?;
        let write=disk.write(&saved,false);
        disk.confirm_pending_publication().map_err(|_|Failure::Unavailable)?;
        if disk.read().map_err(|_|Failure::Unavailable)?.as_deref()!=Some(saved.as_slice()){
            let _=write;return Err(Failure::Unavailable);
        }
        *staged=None;
        // Generated profile fragments contain no key. Keep them private rather
        // than risk deleting a directory referenced by an uncertain manifest.
        Ok(self.view(&saved,&candidate,checked))
    }

    pub(super) fn model_replacement_pending(&self)->bool{
        self.model_replacement.lock().map(|pending|pending.is_some()).unwrap_or(true)
    }

    fn model_replacement_scope<'a>(&self, raw:&Value, checked:&'a Gateway, agent:&str)->Option<&'a Value>{
        let scope=self.generated_model_scope.as_ref()?;
        if self.setup_only || self.agents.as_slice() != ["local"] || agent != "local" {
            return None;
        }
        generated_model_replacement_scope(raw, checked, scope)
    }

    fn model_replacement_view(&self,raw:&Value,profile:&Value,agent:&Agent)->Value{
        if agent.id!="local" {return json!({"available":false,"reason":"workspaceOnly"});}
        if self.model_replacement_pending(){return json!({"available":false,"pending":true});}
        // Only the unchanged generated profile admitted at process startup may
        // acquire a replacement. No host edit silently enlarges web authority.
        let checked=Gateway::load(raw.clone(),&self.environment).ok();
        if self.model_replacement_scope(raw,match checked.as_ref(){Some(checked)=>checked,None=>return json!({"available":false,"reason":"workspaceOnly"})},&agent.id).is_none(){return json!({"available":false,"reason":"workspaceOnly"});}
        self.model_replacement_nonce.lock().map(|nonce|super::setup_web::replacement_offer(profile,&self.environment,*nonce)).unwrap_or_else(|_|json!({"available":false,"reason":"hostApprovalRequired"}))
    }

    /// Stage a fresh isolated profile for the same admitted destination.
    /// No runtime is changed, and no old credential is copied to the new one.
    pub(super) fn stage_model_replacement(&self,agent:&str,expected:&str,selection:&str,input:super::setup_web::HarnessInput,previous_chat:Option<Uuid>)->std::result::Result<Value,Failure>{
        let disk=self.disk.lock().map_err(|_|Failure::Unavailable)?;
        let (bytes,mut raw)=self.read(&disk)?;
        if revision(self.nonce,&bytes)!=expected{return Err(Failure::Changed);}
        let mut pending=self.model_replacement.lock().map_err(|_|Failure::Unavailable)?;
        if pending.is_some(){return Err(Failure::Changed);}
        let checked=Gateway::load(raw.clone(),&self.environment).map_err(|_|Failure::InvalidGateway)?;
        let profile=self.model_replacement_scope(&raw,&checked,agent).ok_or(Failure::InvalidField)?;
        let nonce=*self.model_replacement_nonce.lock().map_err(|_|Failure::Unavailable)?;
        let prepared=super::setup_web::prepare_replacement(&self.manifest_root,profile,selection,input,previous_chat,&self.environment,nonce).map_err(|_|Failure::InvalidField)?;
        raw["agents"][0]["config"]["acp"]["backends"]["soulsteads"]=prepared.profile;
        // The only new-chat choice is exactly this reviewed native backend.
        raw["privateWorkspace"]["backendChoices"]=json!({"local":["soulsteads"]});
        let checked=Gateway::load(raw.clone(),&self.environment).map_err(|_|Failure::InvalidGateway)?;
        if disk.read().map_err(|_|Failure::Unavailable)?.as_deref()!=Some(bytes.as_slice()){return Err(Failure::Changed);}
        let saved=serde_json::to_vec_pretty(&raw).map_err(|_|Failure::InvalidField)?;
        // Fence all sends/new chats before potentially uncertain publication.
        // Hold the old private bytes only for an explicit pre-restart cancel.
        let staged_revision=revision(self.nonce,&saved);
        *pending=Some(PendingModelProfile{original:bytes.clone(),original_revision:expected.to_owned(),staged_revision});
        let _=prepared.directory.keep();
        let _write=disk.write(&saved,false);
        disk.confirm_pending_publication().map_err(|_|Failure::Unavailable)?;
        let confirmed=disk.read().map_err(|_|Failure::Unavailable)?;
        if confirmed.as_deref()!=Some(saved.as_slice()){
            if confirmed.as_deref()==Some(bytes.as_slice()){*pending=None;}
            return Err(Failure::Unavailable);
        }
        drop(pending);
        Ok(self.view(&saved,&raw,checked))
    }

    /// Revert only the exact revision staged by this live editor, not host
    /// edits or a profile that was already activated by a service restart.
    pub(super) fn cancel_model_replacement(&self,expected:&str)->std::result::Result<Value,Failure>{
        let disk=self.disk.lock().map_err(|_|Failure::Unavailable)?;
        let (bytes,_)=self.read(&disk)?;
        if revision(self.nonce,&bytes)!=expected{return Err(Failure::Changed);}
        let mut pending=self.model_replacement.lock().map_err(|_|Failure::Unavailable)?;
        let snapshot=pending.as_ref().ok_or(Failure::InvalidField)?;
        if expected!=snapshot.staged_revision && expected!=snapshot.original_revision{return Err(Failure::Changed);}
        let original=snapshot.original.clone();
        let raw=crate::settings::parse_object(std::str::from_utf8(&original).map_err(|_|Failure::InvalidGateway)?).map_err(|_|Failure::InvalidGateway)?;
        let checked=Gateway::load(raw.clone(),&self.environment).map_err(|_|Failure::InvalidGateway)?;
        if disk.read().map_err(|_|Failure::Unavailable)?.as_deref()!=Some(bytes.as_slice()){return Err(Failure::Changed);}
        *self.model_replacement_nonce.lock().map_err(|_|Failure::Unavailable)?=Uuid::new_v4();
        if bytes!=original{
            let _write=disk.write(&original,false);
            disk.confirm_pending_publication().map_err(|_|Failure::Unavailable)?;
            if disk.read().map_err(|_|Failure::Unavailable)?.as_deref()!=Some(original.as_slice()){return Err(Failure::Unavailable);}
        }
        *pending=None;
        drop(pending);
        Ok(self.view(&original,&raw,checked))
    }

    fn view(&self, bytes: &[u8], raw: &Value, checked: Gateway) -> Value {
        let revision = revision(self.nonce, bytes);
        let setup_staged=self.setup_only && checked.workspace.as_ref().is_some_and(|workspace| !workspace.setup_only());
        let setup_backend=setup_staged.then(|| checked.agents.first()
            .and_then(|agent| agent.config["acp"]["defaultBackend"].as_str()).map(str::to_owned)).flatten();
        let setup_provider=setup_staged.then(||checked.agents.first().and_then(|agent|
            crate::backend::harness_generated::Generated::read(&agent.config["acp"]["backends"]["soulsteads"]).ok().flatten()).map(|generated|generated.view())).flatten();
        let setup_candidates=if self.setup_only && !setup_staged {
            self.setup_selection_nonce.lock().map(|nonce|super::setup_web::candidates(&self.environment,*nonce)).unwrap_or_default()
        }else{Vec::new()};
        let mut network = checked
            .workspace
            .as_ref()
            .map(|workspace| workspace.agent_network().clone())
            .unwrap_or_default();
        network.peers.retain(|peer| {
            self.agents.contains(&peer.agent)
                && matches!(peer.backend.as_str(), "codex" | "opencode")
        });
        for peer in &mut network.peers {
            peer.allowed_senders
                .retain(|sender| sender != &peer.agent && self.agents.contains(sender));
        }
        let agents: Vec<_> = checked.agents.into_iter().filter(|agent| self.agents.contains(&agent.id))
            .filter_map(|agent| {
                let raw_agent = raw["agents"].as_array()?.iter().find(|row| row["id"].as_str() == Some(&agent.id))?;
                let acp = &agent.config["acp"];
                let backends: Vec<_> = BACKENDS.iter().map(|(id, label)| {
                    let raw_acp = &raw_agent["config"]["acp"];
                    let profile = raw_acp["backends"].get(*id).or_else(|| (*id == "opencode").then_some(raw_acp));
                    let defaults = profile.and_then(|profile| SessionDefaults::read(profile).ok()).unwrap_or_default();
                    let mut info = json!({"id":id, "label":label, "available": valid_backend(&agent.config, id, &self.environment).is_ok(),
                        "sessionDefaults":defaults});
                    if *id == "soulsteads" {
                        if let Ok(Some(generated))=crate::backend::harness_generated::Generated::read(&acp["backends"]["soulsteads"]) {
                            info["harnessGenerated"]=generated.view();
                            // Only the exact active raw profile may carry a
                            // verification observation, including its credential
                            // binding. A host edit or pending profile cannot
                            // inherit the old profile's green status.
                            if profile==self.generated_model_scope.as_ref() && !self.model_replacement_pending() {
                                if let Ok(Some(identity))=crate::backend::harness_generated::Generated::binding_key(&acp["backends"]["soulsteads"]){info["harnessProfileIdentity"]=identity.into();}
                            }
                            info["modelReplacement"]=self.model_replacement_view(raw,&acp["backends"]["soulsteads"],&agent);
                        }
                    }
                    if *id == "soulsteads" && profile.is_some_and(|p| p.get("workspaceHarnessProvider").is_some()) {
                        info["harnessProviderEnrolled"] = true.into();
                        if let Some(catalog) = self.harness_catalog(raw_agent, &agent) {
                            info["harnessProvider"] = catalog.view();
                        }
                    }
                    info
                }).collect();
                let selected = acp["defaultBackend"].as_str().unwrap_or("opencode");
                let selected = BACKENDS.iter().any(|(id, _)| *id == selected).then_some(selected);
                let mut connectors = configuration_fields::connector_cards(&raw_agent["config"], &agent.config);
                for card in connectors.as_array_mut().into_iter().flatten() {
                    let Some(id) = card["id"].as_str().map(str::to_owned) else { continue; };
                    if self.credential_setup.get(&agent.id).is_some_and(|ids| ids.contains(&id)) {
                        card["credentialSetupEnrolled"] = true.into();
                    }
                    if self.credential_grant_for_agent(raw,&agent,&id).is_some() {
                        let status = self.authentication_for(&agent.id,&id,&revision);
                        card["credentialSetupAllowed"] = true.into();
                        card["credentialAuthentication"] = json!(status);
                    }
                }
                let mut view = json!({"id":agent.id, "connectors":connectors,
                    "backends":backends, "defaultBackend":selected,
                    "messageCooldown":configuration_fields::cooldown_view(&raw_agent["config"], &agent.config)});
                if let Some(directory) = self.directory_view(raw, &agent) {
                    view["directory"] = directory;
                }
                    view["telegramCredentialWriteAllowed"] = json!(self.credential_write_allowed(raw, &agent.id));
                Some(view)
            }).collect();
        json!({"setupOnly": self.setup_only, "setupCompletionStaged":setup_staged,"setupCompletionBackend":setup_backend,"setupCompletionProvider":setup_provider,"setupCandidates":setup_candidates, "pendingRestart": revision != self.started, "revision":revision, "agents":agents,
            "telegramLiveApplyEnrolled": self.telegram_live_apply && raw["privateWorkspace"]["telegramLiveApply"] == true,
            "agentNetwork":{"supported":cfg!(feature = "agent-network"),"settings":network}})
    }

    pub(super) fn get(&self) -> std::result::Result<Value, Failure> {
        let disk = self.disk.lock().map_err(|_| Failure::Unavailable)?;
        let (bytes, raw) = self.read(&disk)?;
        let checked =
            Gateway::load(raw.clone(), &self.environment).map_err(|_| Failure::InvalidGateway)?;
        Ok(self.view(&bytes, &raw, checked))
    }

    pub(super) fn save(&self, change: Change) -> std::result::Result<Value, Failure> {
        if self.setup_only { return Err(Failure::InvalidGateway); }
        let disk = self.disk.lock().map_err(|_| Failure::Unavailable)?;
        if self.model_replacement_pending(){return Err(Failure::Changed);}
        let (bytes, mut raw) = self.read(&disk)?;
        if let Change::AgentNetwork {
            revision: expected,
            network,
        } = &change
        {
            if &revision(self.nonce, &bytes) != expected {
                return Err(Failure::Changed);
            }
            if !cfg!(feature = "agent-network") || network.peers.len() > 32 {
                return Err(Failure::InvalidGateway);
            }
            let value = serde_json::to_value(network).map_err(|_| Failure::InvalidField)?;
            let changed = raw["privateWorkspace"].get("agentNetwork") != Some(&value);
            raw["privateWorkspace"]["agentNetwork"] = value;
            return self.persist(&disk, &bytes, raw, changed, None);
        }
        let (agent, expected) = match &change {
            Change::Connector {
                agent, revision, ..
            }
            | Change::Backend {
                agent, revision, ..
            }
            | Change::AgentDirectory {
                agent, revision, ..
            }
            | Change::AgentCooldown {
                agent, revision, ..
            }
            | Change::BackendProfile {
                agent, revision, ..
            }
            | Change::HarnessProvider {
                agent, revision, ..
            } => (agent, revision),
            Change::AgentNetwork { .. } => unreachable!("handled above"),
        };
        if &revision(self.nonce, &bytes) != expected {
            return Err(Failure::Changed);
        }
        if !self.agents.contains(agent) {
            return Err(Failure::UnknownAgent);
        }
        if let Change::Connector { connector, values, .. } = &change {
            if values.get("enabled") == Some(&Value::Bool(true)) && self.credential_enrolled(agent,connector) {
                let checked = Gateway::load(raw.clone(),&self.environment).map_err(|_| Failure::InvalidGateway)?;
                let effective = checked.agents.iter().find(|row| row.id == *agent).ok_or(Failure::UnknownAgent)?;
                if effective.config[connector]["enabled"] != true
                    && (self.credential_grant(&raw,&checked,agent,connector).is_none()
                        || !self.authentication_for(agent,connector,expected).can_enable())
                {
                    return Err(Failure::InvalidField);
                }
            }
        }
        let directory = match &change {
            Change::AgentDirectory {
                choice, confirmed, ..
            } => {
                let choices = self.directory_scope(&raw, agent).ok_or(Failure::InvalidField)?;
                // The previous effective path must remain selectable for restoring existing chats.
                let checked = Gateway::load(raw.clone(), &self.environment).map_err(|_| Failure::InvalidGateway)?;
                let current = checked.agents.iter().find(|entry| &entry.id == agent).ok_or(Failure::UnknownAgent)?;
                let current = current.config["acp"]["agentHome"].as_str().ok_or(Failure::InvalidGateway)?;
                directory_choices::selection(choices, current).ok_or(Failure::InvalidField)?;
                if choice == directory_choices::DEFAULT {
                    None
                } else {
                    let choice = choices.get(choice).ok_or(Failure::InvalidField)?;
                    let (detected, usable) = choice.inspect().map_err(|_| Failure::InvalidField)?;
                    if !usable || detected.kind == "unconfirmed" && !confirmed {
                        return Err(Failure::InvalidField);
                    }
                    Some(choice.workdir().to_owned())
                }
            }
            _ => None,
        };
        if matches!(&change, Change::HarnessProvider { .. }) {
            let checked = Gateway::load(raw.clone(), &self.environment)
                .map_err(|_| Failure::InvalidGateway)?;
            let configured = checked
                .agents
                .iter()
                .find(|entry| entry.id.as_str() == agent.as_str())
                .ok_or(Failure::UnknownAgent)?;
            let row = raw["agents"]
                .as_array()
                .and_then(|rows| {
                    rows.iter()
                        .find(|row| row["id"].as_str() == Some(agent.as_str()))
                })
                .ok_or(Failure::UnknownAgent)?;
            // The exact host enrollment is checked before mutating the raw manifest,
            // including all provider environment bindings other than the selected URL.
            self.harness_catalog(row, configured)
                .ok_or(Failure::InvalidField)?;
        }
        let row = raw["agents"]
            .as_array_mut()
            .ok_or(Failure::InvalidGateway)?
            .iter_mut()
            .find(|row| row["id"].as_str() == Some(agent))
            .ok_or(Failure::UnknownAgent)?;
        let agent_name = agent.clone();
        let before = row["config"].clone();
        let selected = match change {
            Change::AgentCooldown { seconds, .. } => {
                configuration_fields::update_cooldown(&mut row["config"], seconds)
                    .map_err(Failure::CooldownField)?;
                None
            }
            Change::AgentDirectory { .. } => {
                match directory {
                    Some(path) => {
                        let config = row["config"]
                            .as_object_mut()
                            .ok_or(Failure::InvalidGateway)?;
                        config
                            .entry("acp")
                            .or_insert_with(|| json!({}))
                            .as_object_mut()
                            .ok_or(Failure::InvalidGateway)?
                            .insert("agentHome".into(), Value::String(path));
                    }
                    None => {
                        if let Some(acp) = row["config"]["acp"].as_object_mut() {
                            acp.remove("agentHome");
                        }
                    }
                }
                None
            }
            Change::Connector {
                connector, values, ..
            } => {
                configuration_fields::update_connector(&mut row["config"], &connector, values)
                    .map_err(|error| {
                        error.downcast_ref::<configuration_fields::AttachmentRangeError>()
                            .map(|range| Failure::AttachmentRange(range.0))
                            .unwrap_or(Failure::InvalidField)
                    })?;
                None
            }
            Change::BackendProfile {
                backend, values, ..
            } => {
                if !BACKENDS.iter().any(|(id, _)| *id == backend) {
                    return Err(Failure::InvalidBackend);
                }
                let object = row["config"]
                    .as_object_mut()
                    .ok_or(Failure::InvalidGateway)?;
                let acp = object
                    .entry("acp")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or(Failure::InvalidGateway)?;
                // Preserve OpenCode's top-level ACP fallback. Creating a partial
                // backends.opencode object would replace its launch profile.
                let explicit_opencode = acp
                    .get("backends")
                    .and_then(|profiles| profiles.get("opencode"))
                    .is_some_and(Value::is_object);
                let profile = if backend == "opencode" && !explicit_opencode {
                    acp
                } else {
                    acp.entry("backends")
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                        .ok_or(Failure::InvalidGateway)?
                        .entry(backend.clone())
                        .or_insert_with(|| json!({}))
                        .as_object_mut()
                        .ok_or(Failure::InvalidGateway)?
                };
                if backend == "soulsteads" && (profile.contains_key("workspaceHarnessProvider") || profile.contains_key(crate::backend::harness_generated::FIELD)) {
                    return Err(Failure::InvalidField);
                }
                SessionDefaults::save(profile, values).map_err(|_| Failure::InvalidField)?;
                Some(backend)
            }
            Change::HarnessProvider { preset, .. } => {
                Catalog::select(&mut row["config"]["acp"]["backends"]["soulsteads"], &preset)
                    .map_err(|_| Failure::InvalidField)?;
                Some("soulsteads".into())
            }
            Change::Backend { backend, .. } => {
                if !BACKENDS.iter().any(|(id, _)| *id == backend) {
                    return Err(Failure::InvalidBackend);
                }
                let object = row["config"]
                    .as_object_mut()
                    .ok_or(Failure::InvalidGateway)?;
                let acp = object
                    .entry("acp")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or(Failure::InvalidGateway)?;
                acp.insert("defaultBackend".into(), Value::String(backend.clone()));
                Some(backend)
            }
            Change::AgentNetwork { .. } => unreachable!("handled above"),
        };
        let changed = before != row["config"];
        self.persist(
            &disk,
            &bytes,
            raw,
            changed,
            selected.map(|id| (agent_name, id)),
        )
    }

    fn persist(
        &self,
        disk: &Disk,
        bytes: &[u8],
        raw: Value,
        changed: bool,
        selected: Option<(String, String)>,
    ) -> std::result::Result<Value, Failure> {
        // Use the same gateway validation as startup, but never start or probe connectors.
        let checked =
            Gateway::load(raw.clone(), &self.environment).map_err(|_| Failure::InvalidGateway)?;
        if let Some((agent_name, id)) = selected {
            let agent = checked
                .agents
                .iter()
                .find(|agent| agent.id == agent_name)
                .ok_or(Failure::UnknownAgent)?;
            valid_backend(&agent.config, &id, &self.environment)
                .map_err(|_| Failure::InvalidBackend)?;
        }
        if !changed {
            return Ok(self.view(bytes, &raw, checked));
        }
        let mut saved = serde_json::to_vec_pretty(&raw).map_err(|_| Failure::InvalidField)?;
        saved.push(b'\n');
        // Serialize browser edits and detect host changes again just before atomic replacement.
        if disk.read().map_err(|_| Failure::Unavailable)?.as_deref() != Some(bytes) {
            return Err(Failure::Changed);
        }
        disk.write(&saved, false)
            .map_err(|_| Failure::Unavailable)?;
        Ok(self.view(&saved, &raw, checked))
    }
}

/// Host-only typed setup, never dispatched over HTTP. Edits require the same
/// stopped gateway state lock and private manifest publication as the service.
pub enum OfflineChange {
    Cooldown { seconds: u64 },
    Connector {
        connector: String,
        values: Map<String, Value>,
        details: Map<String, Value>,
    },
    Backend {
        backend: String,
        values: Map<String, Value>,
    },
    Directory {
        choice: String,
        path: Option<std::path::PathBuf>,
        working_directory: Option<std::path::PathBuf>,
        confirmed: bool,
    },
    SelectEndpoint {
        preset: String,
    },
    EnrollEndpoint {
        preset: String,
        details: Map<String, Value>,
    },
}

/// Parse bounded, duplicate-free private setup input without including user
/// fields or values in any error.
pub fn parse_setup_details(input: &str) -> Result<Map<String, Value>> {
    ensure!(input.len() <= 65536, "Private JSON input exceeds 64 KiB");
    crate::settings::parse_object(input)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .context("Expected one duplicate-free JSON object on private input")
}

/// Enroll a host-reviewed directory choice (if requested), retain the
/// existing admitted cwd as a restorable choice, and return the safe selection.
/// No directory or profile is created, read for content, or modified.
fn offline_directory_choice(
    raw: &mut Value,
    initial: &Gateway,
    agent: &Agent,
    choice: &str,
    path: Option<&Path>,
    working_directory: Option<&Path>,
    confirmed: bool,
) -> Result<Option<String>> {
    let ws = initial
        .workspace
        .as_ref()
        .context("Private Workspace required")?;
    let current = agent.config["acp"]["agentHome"]
        .as_str()
        .context("No current working directory")?;
    let mut choices = raw["privateWorkspace"]["directoryChoices"]
        .get(agent.id.as_str())
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Some(path) = path {
        let path = path
            .to_str()
            .context("Use an existing UTF-8 absolute directory")?;
        ensure!(
            choice != directory_choices::DEFAULT && choices.get(choice).is_none(),
            "Choose a new directory label"
        );
        let mut candidate = json!({"path":path});
        if let Some(workdir) = working_directory {
            candidate["workingDirectory"] = json!(
                workdir
                    .to_str()
                    .context("Use an existing UTF-8 absolute working directory")?
            );
        }
        let new: directory_choices::DirectoryChoice = serde_json::from_value(candidate.clone())?;
        choices[choice] = candidate;
        // An existing nonempty cwd must remain restorable. If no host choice
        // names it yet, enroll the exact current workable directory with a
        // deterministic unused label; never infer or import a profile path.
        let parsed: directory_choices::Choices = serde_json::from_value(choices.clone())?;
        if !current.is_empty()
            && current != new.workdir()
            && directory_choices::selection(&parsed, current).is_none()
        {
            let previous: directory_choices::DirectoryChoice =
                serde_json::from_value(json!({"path":current}))?;
            ensure!(
                previous.inspect()?.1,
                "Current working directory is not usable as a restore choice"
            );
            let restore = (0..16)
                .map(|index| {
                    if index == 0 {
                        "previous".to_owned()
                    } else {
                        format!("previous-{index}")
                    }
                })
                .find(|label| choices.get(label).is_none())
                .context("No unused restore label")?;
            choices[restore] = json!({"path":current});
        }
        raw["privateWorkspace"]["directoryChoices"][agent.id.as_str()] = choices.clone();
    } else {
        ensure!(
            working_directory.is_none(),
            "Provide --path when enrolling a profile working directory"
        );
    }
    let parsed: directory_choices::Choices = serde_json::from_value(choices)?;
    ensure!(
        directory_choices::valid_choices(&parsed, [&initial.state, ws.directory()]),
        "Invalid enrolled directory choices"
    );
    ensure!(
        directory_choices::selection(&parsed, current).is_some(),
        "Current working directory must remain a restorable choice"
    );
    if choice == directory_choices::DEFAULT {
        return Ok(None);
    }
    let candidate = parsed.get(choice).context("Unknown directory choice")?;
    let (detected, usable) = candidate.inspect()?;
    ensure!(
        usable && (detected.kind != "unconfirmed" || confirmed),
        "Directory unavailable, profile-only, or needs explicit confirmation"
    );
    Ok(Some(candidate.workdir().to_owned()))
}

/// Return only a safe operation result, never a provider URL or credential.
pub fn configure_offline(
    path: &Path,
    ambient: BTreeMap<String, String>,
    agent: &str,
    edit: OfflineChange,
) -> Result<()> {
    configure_offline_impl(path, ambient, agent, edit, None)
}

/// Same stopped host transaction, bound to the exact settings reviewed before
/// interactive prompts. The revision is an in-memory local capability only.
pub fn configure_offline_reviewed(
    path: &Path,
    ambient: BTreeMap<String, String>,
    agent: &str,
    edit: OfflineChange,
    reviewed: [u8; 32],
) -> Result<()> {
    configure_offline_impl(path, ambient, agent, edit, Some(reviewed))
}

/// Shared single-agent generated profile scope. A host or browser cannot
/// repurpose this operation for a linked profile, enabled transport, peer
/// network, or other preexisting backend. Browser calls supply the exact
/// startup profile; stopped-host calls supply the reviewed manifest profile.
fn generated_model_replacement_scope<'a>(
    raw: &Value,
    checked: &'a Gateway,
    scope: &Value,
) -> Option<&'a Value> {
    let workspace = checked.workspace.as_ref()?;
    if workspace.setup_only() || workspace.agents.as_slice() != ["local"]
        || checked.agents.len() != 1 { return None; }
    let current = checked.agents.first()?;
    let row = raw["agents"].as_array()?.first()?;
    let acp = &row["config"]["acp"];
    let ws = &raw["privateWorkspace"];
    let choices = ws.get("backendChoices");
    if current.id != "local" || current.home_link.is_some() || row["id"] != "local"
        || acp["defaultBackend"] != "soulsteads" || acp["backends"].as_object()?.len() != 1
        || &acp["backends"]["soulsteads"] != scope
        || PLATFORMS.iter().any(|platform| current.config[*platform]["enabled"] == true)
        || current.config["agentMessaging"]["enabled"] == true
        || current.config["agentMessaging"]["tools"]["enabled"] == true
        || workspace.agent_network().enabled || !ws["goalStatus"].is_null()
        || choices.is_some_and(|choices| choices != &json!({"local":["soulsteads"]}) && choices != &json!({})) {
        return None;
    }
    let profile = &current.config["acp"]["backends"]["soulsteads"];
    crate::backend::harness_generated::Generated::read(profile).ok()??;
    Some(profile)
}

/// Replace the exact profile reviewed locally while the gateway is stopped.
/// The caller must present the in-memory inspect_setup_revision digest after
/// explicit operator confirmation. No raw key, command or destination argument,
/// no launch, and no journal mutation. The new model starts in a new chat.
pub fn replace_generated_model_offline_reviewed(
    path: &Path,
    ambient: BTreeMap<String, String>,
    protocol: &str,
    model: &str,
    use_host_key: bool,
    reviewed: [u8; 32],
) -> Result<()> {
    let hint = std::cell::Cell::new("Check the owner-only Workspace manifest.");
    let operation = || -> Result<()> {
        ConfigurationEditor::validate_manifest_path(path)?;
        let parent = path.parent().context("Missing manifest directory")?;
        let name = path.file_name().and_then(|v| v.to_str()).context("Invalid manifest name")?;
        let before = Disk::read_snapshot(parent, name, LIMIT)?.context("Missing manifest")?;
        let environment = crate::config::settings_environment(&std::env::current_dir()?, ambient)?;
        hint.set("Saved setup or environment changed while reviewed. Inspect and confirm again.");
        ensure!(setup_revision(&before, &environment) == reviewed, "Reviewed setup changed");
        let mut raw = crate::settings::parse_object(std::str::from_utf8(&before)?)?;
        hint.set("Only a reviewed, local Workspace generated Harness profile can be replaced. Disable external transports and use the existing host-approved model endpoint.");
        let initial = Gateway::load(raw.clone(), &environment)?;
        let workspace = initial.workspace.as_ref().context("Missing private Workspace")?;
        ensure!(workspace.configuration_editor_enabled()?, "Workspace owner editor not admitted");
        let original = &raw["agents"][0]["config"]["acp"]["backends"]["soulsteads"];
        let profile = generated_model_replacement_scope(&raw, &initial, original).context("Unsupported profile scope")?;
        hint.set("Stop Messaging before editing saved model settings.");
        let state = Disk::open(&initial.state, "sessions.json", LIMIT)?;
        let disk = Disk::open(parent, name, LIMIT)?;
        hint.set("Saved model settings changed. Inspect and confirm again.");
        ensure!(disk.read()?.as_deref() == Some(before.as_slice()), "Manifest changed");
        hint.set("The stopped Workspace owner journal could not be safely inspected. Start and stop Messaging normally to settle interrupted work, then retry.");
        super::server::with_stopped_model_conversation(workspace, |previous| {
            hint.set("Check the supported model protocol, model ID, host-approved destination and selected host credential.");
            let prepared = super::setup_web::prepare_host_replacement(parent, profile, protocol, model, use_host_key, previous, &environment)?;
            raw["agents"][0]["config"]["acp"]["backends"]["soulsteads"] = prepared.profile;
            raw["privateWorkspace"]["backendChoices"] = json!({"local":["soulsteads"]});
            Gateway::load(raw.clone(), &environment)?;
            state.rebind()?;
            hint.set("Saved model settings changed. Inspect and confirm again.");
            ensure!(disk.read()?.as_deref() == Some(before.as_slice()), "Manifest changed");
            let saved = serde_json::to_vec_pretty(&raw)?;
            // Preserve the newly referenced private profile on uncertain publication.
            let _ = prepared.directory.keep();
            hint.set("Could not confirm saved model publication. Inspect saved settings before any further change.");
            let write = disk.write(&saved, false);
            disk.confirm_pending_publication()?;
            if disk.read()?.as_deref() == Some(saved.as_slice()) { return Ok(()); }
            write?;
            anyhow::bail!("Model publication unconfirmed")
        })
    };
    // Never disclose a dependency's raw config, key, path, or response text.
    operation().map_err(|_| anyhow::anyhow!("{}", hint.get()))
}

fn setup_revision(bytes: &[u8], environment: &BTreeMap<String, String>) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
    for (key, value) in environment {
        for part in [key, value] {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part.as_bytes());
        }
    }
    hash.finalize().into()
}

fn configure_offline_impl(
    path: &Path,
    ambient: BTreeMap<String, String>,
    agent: &str,
    edit: OfflineChange,
    reviewed: Option<[u8; 32]>,
) -> Result<()> {
    let stage = std::cell::Cell::new(
        "Check the owner-only Workspace manifest (0600) and private parent directory (0700).",
    );
    let operation = || -> Result<()> {
        ConfigurationEditor::validate_manifest_path(path)?;
        let parent = path.parent().context("Missing manifest directory")?;
        let name = path
            .file_name()
            .and_then(|v| v.to_str())
            .context("Invalid manifest name")?;
        let bytes = Disk::read_snapshot(parent, name, LIMIT)?.context("Missing manifest")?;
        let mut raw = crate::settings::parse_object(std::str::from_utf8(&bytes)?)?;
        let cwd = std::env::current_dir()?;
        let environment = crate::config::settings_environment(&cwd, ambient.clone())?;
        stage.set("Saved setup or environment changed while you reviewed it. No stage saved; rerun the wizard.");
        ensure!(reviewed.is_none_or(|revision| revision == setup_revision(&bytes, &environment)),
            "Reviewed setup changed");
        stage.set("Check the saved gateway configuration, selected agent and environment.");
        let initial = Gateway::load(raw.clone(), &environment)?;
        let before = raw.clone();
        let workspace = initial
            .workspace
            .as_ref()
            .context("Private Workspace is not configured")?;
        if workspace.setup_only() {
            stage.set("The Workspace is setup-only. Stop Messaging, then run workspace setup --prepare --complete --backend with the same directory and port before editing agents.");
            anyhow::bail!("Setup-only Workspace");
        }
        ensure!(
            workspace.includes(agent),
            "Choose an agent belonging to the Private Workspace"
        );
        // The gateway acquires this directory lock before starting an editor or
        // provider; keeping it until publication prevents a concurrent start.
        stage.set("Stop Messaging before editing saved setup.");
        let _state = Disk::open(&initial.state, "sessions.json", LIMIT)
            .map_err(|_| anyhow::anyhow!("Stop the gateway before editing saved setup"))?;
        let disk = Disk::open(parent, name, LIMIT)
            .map_err(|_| anyhow::anyhow!("Stop the gateway before editing saved setup"))?;
        stage.set("The saved manifest changed. Inspect it and retry.");
        ensure!(
            disk.read()?.as_deref() == Some(bytes.as_slice()),
            "Manifest changed; retry"
        );
        let initial_agent = initial
            .agents
            .iter()
            .find(|entry| entry.id == agent)
            .context("Unknown Workspace agent")?;
        let directory = match &edit {
            OfflineChange::Directory { choice, path, working_directory, confirmed } => {
                stage.set("Choose an admitted directory or enroll an existing canonical service-user-controlled path. Profiles need a separate reviewed working directory; uncertain detection requires --confirm.");
                Some(offline_directory_choice(&mut raw, &initial, initial_agent, choice,
                    path.as_deref(), working_directory.as_deref(), *confirmed)?)
            }
            _ => None,
        };
        let row = raw["agents"]
            .as_array_mut()
            .context("Invalid agents")?
            .iter_mut()
            .find(|row| row["id"].as_str() == Some(agent))
            .context("Unknown Workspace agent")?;
        let config = &mut row["config"];
        let edited_connector = match &edit {
            OfflineChange::Connector { connector, .. } => Some(connector.clone()),
            _ => None,
        };
        let selected = match edit {
            OfflineChange::Cooldown { seconds } => {
                stage.set("Message cooldown must be a whole number from 0 to 600 seconds.");
                if let Err(message) = configuration_fields::update_cooldown(config, json!(seconds)) {
                    stage.set(message);
                    anyhow::bail!("Invalid or host-managed message cooldown");
                }
                None
            }
            OfflineChange::Connector {
                connector,
                values,
                details,
            } => {
                stage.set("Check the connector name, allowed users and typed fields; use private input for its credential and server URL.");
                if values.contains_key("allowedUsers") && initial_agent.config[&connector]["allowAllUsers"] == true {
                    stage.set("This connector has an explicit host allow-all policy. Change that policy on the host before setting a restricted user list.");
                    anyhow::bail!("Host-managed allow-all policy");
                }
                if !values.is_empty() {
                    configuration_fields::update_connector(config, &connector, values)?;
                }
                if !details.is_empty() {
                    configuration_fields::update_host_connector(config, &connector, details, true)?;
                }
                None
            }
            OfflineChange::Backend { backend, values } => {
                stage.set("Choose an installed backend and valid new-session option IDs.");
                ensure!(
                    BACKENDS.iter().any(|(id, _)| *id == backend),
                    "Unknown backend"
                );
                let acp = config
                    .as_object_mut()
                    .context("Invalid agent")?
                    .entry("acp")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .context("Invalid ACP configuration")?;
                if !values.is_empty() {
                    let explicit_opencode = acp
                        .get("backends")
                        .and_then(|p| p.get("opencode"))
                        .is_some_and(Value::is_object);
                    let profile = if backend == "opencode" && !explicit_opencode {
                        &mut *acp
                    } else {
                        acp.entry("backends")
                            .or_insert_with(|| json!({}))
                            .as_object_mut()
                            .context("Invalid backend profiles")?
                            .entry(backend.clone())
                            .or_insert_with(|| json!({}))
                            .as_object_mut()
                            .context("Invalid backend profile")?
                    };
                    if backend == "soulsteads" && (profile.contains_key("workspaceHarnessProvider")
                        || profile.contains_key(crate::backend::harness_generated::FIELD)) {
                        stage.set("The reviewed native profile pins model and endpoint. Select its enrolled preset when available or create a separate reviewed native profile.");
                        anyhow::bail!("Native model is pinned");
                    }
                    SessionDefaults::save(profile, values)?;
                }
                acp.insert("defaultBackend".into(), json!(backend));
                Some(backend)
            }
            OfflineChange::Directory { .. } => {
                let selected = directory.context("Directory selection missing")?;
                let acp = config
                    .as_object_mut()
                    .context("Invalid agent")?
                    .entry("acp")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .context("Invalid ACP configuration")?;
                if let Some(path) = selected {
                    acp.insert("agentHome".into(), json!(path));
                } else {
                    acp.remove("agentHome");
                }
                None
            }
            OfflineChange::SelectEndpoint { preset } => {
                if config["acp"]["backends"]["soulsteads"].get(crate::backend::harness_generated::FIELD).is_some() {
                    stage.set("The generated native profile pins its reviewed endpoint and model. Use a separate reviewed native profile.");
                    anyhow::bail!("Generated native model is pinned");
                }
                stage.set("Select a host-enrolled native Harness endpoint preset.");
                Catalog::select(&mut config["acp"]["backends"]["soulsteads"], &preset)?;
                Some("soulsteads".into())
            }
            OfflineChange::EnrollEndpoint { preset, details } => {
                if config["acp"]["backends"]["soulsteads"].get(crate::backend::harness_generated::FIELD).is_some() {
                    stage.set("The generated native profile pins its reviewed endpoint and model. Use a separate reviewed native profile.");
                    anyhow::bail!("Generated native model is pinned");
                }
                stage.set("A dedicated native Harness profile is required. First preset must match the current resolved endpoint and model; check the preset ID, URL and model.");
                // The host declares that the reviewed Harness profile uses
                // HARNESS_BASE_URL; the first preset must match its current
                // resolved value so existing native session identity stays valid.
                ensure!(details.len() == 2, "Supply only baseUrl and model");
                let endpoint = details
                    .get("baseUrl")
                    .and_then(Value::as_str)
                    .context("Supply only baseUrl and model")?;
                let model = details
                    .get("model")
                    .and_then(Value::as_str)
                    .context("Supply only baseUrl and model")?;
                let profile = &mut config["acp"]["backends"]["soulsteads"];
                if Catalog::read(profile)?.is_none() {
                    ensure!(initial_agent.config["acp"]["backends"]["soulsteads"]["env"]["HARNESS_BASE_URL"].as_str() == Some(endpoint),
                        "First preset must match the current resolved native Harness endpoint");
                    if let Some(old_model) = profile["sessionDefaults"]["model"].as_str() {
                        ensure!(
                            old_model == model,
                            "First preset must match the current session default model"
                        );
                    }
                    ensure!(
                        profile.is_object(),
                        "Native Harness launch profile is not configured"
                    );
                    profile["env"]["HARNESS_BASE_URL"] = json!(endpoint);
                    profile["sessionDefaults"]["model"] = json!(model);
                    profile["workspaceHarnessProvider"] = json!({"baseline":preset,"selected":preset,
                        "presets":[{"id":preset,"baseUrl":endpoint,"model":model}]});
                } else {
                    profile["workspaceHarnessProvider"]["presets"]
                        .as_array_mut()
                        .context("Invalid preset catalog")?
                        .push(json!({"id":preset,"baseUrl":endpoint,"model":model}));
                }
                Catalog::read(profile)?
                    .context("Invalid native Harness provider preset enrollment")?;
                Some("soulsteads".into())
            }
        };
        stage.set("The resulting gateway configuration is invalid. Check connector credentials, allowed users and backend compatibility.");
        let checked = Gateway::load(raw.clone(), &environment)?;
        if let Some(connector) = edited_connector.as_deref().filter(|id| matches!(*id, "matrix" | "mattermost")) {
            let checked_agent = checked.agents.iter().find(|entry| entry.id == agent).context("Unknown Workspace agent")?;
            if checked_agent.config[connector]["enabled"] == true {
                stage.set("Specify the host-reviewed Matrix homeserver or Mattermost server URL explicitly, without embedded credentials, query, or fragment.");
                let raw_agent = raw["agents"].as_array().context("Invalid agents")?.iter()
                    .find(|entry| entry["id"].as_str() == Some(agent)).context("Unknown Workspace agent")?;
                ensure!(configuration_fields::explicitly_configured_server(&raw_agent["config"], &checked_agent.config, connector),
                    "No explicitly reviewed connector server URL");
            }
        }
        if let Some(backend) = selected {
            stage.set("The selected backend is unavailable in the current gateway environment.");
            let checked_agent = checked
                .agents
                .iter()
                .find(|entry| entry.id == agent)
                .context("Unknown Workspace agent")?;
            valid_backend(&checked_agent.config, &backend, &environment)?;
        }
        if raw == before {
            return Ok(());
        }
        stage.set("Could not serialize the resulting configuration.");
        let mut saved = serde_json::to_vec_pretty(&raw)?;
        saved.push(b'\n');
        stage.set("The saved manifest changed. Inspect it and retry.");
        ensure!(
            disk.read()?.as_deref() == Some(bytes.as_slice()),
            "Manifest changed; retry"
        );
        if let Some(reviewed) = reviewed {
            stage.set("Saved setup or environment changed while you reviewed it. No stage saved; rerun the wizard.");
            ensure!(reviewed == setup_revision(&bytes, &crate::config::settings_environment(&cwd, ambient)?),
                "Reviewed environment changed");
        }
        stage.set("Save outcome uncertain. Inspect the saved configuration before retrying.");
        disk.write(&saved, false)?;
        Ok(())
    };
    // Inner parse/validation and filesystem errors may include private input.
    // Keep the CLI failure categorical and never emit raw error chains.
    operation().map_err(|error| {
        let message = error.downcast_ref::<configuration_fields::AttachmentRangeError>()
            .map(|range| range.0).unwrap_or_else(|| stage.get());
        anyhow::anyhow!("{}", message)
    })
}

fn revision(nonce: Uuid, bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(nonce.as_bytes());
    hash.update(bytes);
    format!("{:x}", hash.finalize())
}

fn valid_backend(config: &Value, id: &str, environment: &BTreeMap<String, String>) -> Result<()> {
    let acp = &config["acp"];
    let backend = acp["backends"]
        .get(id)
        .filter(|v| v.is_object())
        .or_else(|| (id == "opencode").then_some(acp))
        .context("Missing configured backend")?;
    let command = backend["command"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("Missing configured backend command")?;
    let args = match backend.get("args") {
        Some(args) => serde_json::from_value(args.clone())?,
        None => Vec::<String>::new(),
    };
    let transport = Transport::select(id, backend)?;
    let (executable, _) = crate::adapters::launch::resolve(id, command, args, None, transport)?;
    let path = backend["env"]["PATH"]
        .as_str()
        .or_else(|| environment.get("PATH").map(String::as_str))
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("PATH"));
    ensure!(
        executable_available(Path::new(&executable), path.as_deref()),
        "Backend is not executable in the gateway environment"
    );
    Ok(())
}

fn executable_available(executable: &Path, path: Option<&std::ffi::OsStr>) -> bool {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let runnable = |candidate: &Path| {
        if !candidate.is_file() {
            return false;
        }
        CString::new(candidate.as_os_str().as_bytes()).is_ok_and(|name| {
            // SAFETY: name is NUL-terminated and lives through the access check.
            unsafe {
                libc::faccessat(libc::AT_FDCWD, name.as_ptr(), libc::X_OK, libc::AT_EACCESS) == 0
            }
        })
    };
    if executable.is_absolute() {
        runnable(executable)
    } else if executable.parent() == Some(Path::new("")) {
        // The process working directory changes per session. Only a fixed PATH entry
        // can tell us whether this command will be available consistently.
        path.is_some_and(|path| {
            std::env::split_paths(path)
                .filter(|directory| directory.is_absolute())
                .any(|directory| runnable(&directory.join(executable)))
        })
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_choice_saves_only_the_selected_agents_working_directory() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["agents", "agents/build", "agents/other", "workspace", "project"] {
            let path = root.join(name);
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let raw = json!({
            "stateDir": root.join("agents"),
            "agents": [
                {"id": "build", "config": {"acp": {"command": "/bin/false"}}},
                {"id": "other", "config": {"acp": {"command": "/bin/false"}}}
            ],
            "privateWorkspace": {
                "directory": root.join("workspace"), "owner": "fixture-owner",
                "origin": "http://127.0.0.1:8787", "browserLogin": true,
                "agents": ["build", "other"],
                "directoryChoices": {"build": {"project": {"path": root.join("project")}}}
            }
        });
        let environment = BTreeMap::new();
        let manifest = root.join("gateway.json");
        let original = serde_json::to_vec(&raw).unwrap();
        fs::write(&manifest, &original).unwrap();
        fs::set_permissions(&manifest, fs::Permissions::from_mode(0o600)).unwrap();
        let checked = Gateway::load(raw.clone(), &environment).expect("admit the host's per-agent directory choice");
        let mut relative_launcher = raw.clone();
        relative_launcher["agents"][0]["config"]["acp"]["command"] = "./fixture-adapter".into();
        assert!(Gateway::load(relative_launcher, &environment).err().unwrap().to_string()
            .contains("independent of the working directory"));
        for (backend, key) in [
            ("opencode", "OPENCODE_PATH"), ("codex", "CODEX_PATH"),
            ("claude", "CLAUDE_CODE_EXECUTABLE"), ("claude", "CLAUDE_PATH"),
            ("pi", "PI_PATH"), ("pi", "PI_ACP_PI_COMMAND"),
        ] {
            for command in [format!("builtin:{backend}"), format!("/opt/bin/{backend}-acp-rust")] {
                let mut settings = raw.clone();
                settings["agents"][0]["config"]["acp"]["backends"][backend] = json!({
                    "command": command, "args": [], "env": {key: "./local-backend"}
                });
                assert!(Gateway::load(settings.clone(), &environment).err().is_some_and(|error| error.to_string()
                    .contains("independent of the working directory")), "{command}: {key}");
                settings["agents"][0]["config"]["acp"]["backends"][backend]["env"][key] = "/bin/false".into();
                assert!(Gateway::load(settings, &environment).is_ok(), "absolute {command}: {key}");
            }
        }
        let mut builtin = raw.clone();
        builtin["agents"][0]["config"]["acp"]["command"] = "builtin:opencode".into();
        builtin["agents"][0]["config"]["acp"]["args"] = json!([]);
        assert!(Gateway::load(builtin, &BTreeMap::from([("OPENCODE_PATH".into(), "./ignored".into())])).is_ok());
        let editor = ConfigurationEditor::open(&manifest, checked.workspace.as_ref().unwrap(), environment, &raw).unwrap();
        let before = editor.get().unwrap();
        assert_eq!(before["agents"][0]["directory"]["choices"][0]["type"], "custom");
        assert!(before["agents"][1].get("directory").is_none());
        let change = |agent: &str, choice: &str| serde_json::from_value(json!({
            "kind": "agentDirectory", "agent": agent, "revision": before["revision"], "choice": choice
        })).unwrap();
        assert!(editor.save(change("other", "project")).is_err());
        assert!(editor.save(change("build", "unapproved")).is_err());
        assert_eq!(fs::read(&manifest).unwrap(), original);
        let saved = editor.save(change("build", "project")).unwrap();
        assert_eq!(saved["pendingRestart"], true);
        assert_eq!(saved["agents"][0]["directory"]["selected"], "project");
        assert!(editor.save(change("build", "project")).is_err(), "stale revision");
        let persisted: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
        let mut expected = raw;
        expected["agents"][0]["config"]["acp"]["agentHome"] = json!(root.join("project"));
        assert_eq!(persisted, expected);
        let reset = editor.save(serde_json::from_value(json!({
            "kind": "agentDirectory", "agent": "build", "revision": saved["revision"], "choice": "@default"
        })).unwrap()).unwrap();
        assert_eq!(reset["agents"][0]["directory"]["selected"], "@default");
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(&manifest).unwrap()).unwrap(),
            serde_json::from_slice::<Value>(&original).unwrap());

        // Changing a host enrollment while serving must not give the browser a new target.
        expected["privateWorkspace"]["directoryChoices"]["build"]["replacement"] =
            json!({"path": root.join("workspace-source")});
        let host_edit = serde_json::to_vec(&expected).unwrap();
        fs::write(&manifest, &host_edit).unwrap();
        let fresh = editor.get().unwrap();
        assert!(fresh["agents"][0].get("directory").is_none());
        assert!(editor.save(serde_json::from_value(json!({
            "kind": "agentDirectory", "agent": "build", "revision": fresh["revision"], "choice": "replacement"
        })).unwrap()).is_err());
        assert_eq!(fs::read(&manifest).unwrap(), host_edit);
    }

    #[test]
    fn existing_directory_requires_a_usable_rollback_choice() {
        use std::{fs, os::unix::fs::PermissionsExt};
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["agents", "agents/build", "workspace", "current", "target"] {
            let path = root.join(name);
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let raw = json!({
            "stateDir": root.join("agents"),
            "agents": [{"id": "build", "config": {"acp": {"command": "/bin/false", "agentHome": "~/current"}}}],
            "privateWorkspace": {
                "directory": root.join("workspace"), "owner": "fixture-owner", "origin": "http://127.0.0.1:8787",
                "browserLogin": true, "agents": ["build"], "directoryChoices": {"build": {
                    "current": {"path": root.join("missing"), "workingDirectory": root.join("current")},
                    "target": {"path": root.join("target")}
                }}
            }
        });
        let environment = BTreeMap::from([("HOME".into(), root.to_str().unwrap().to_owned())]);
        let gateway = Gateway::load(raw.clone(), &environment).unwrap();
        let manifest = root.join("gateway.json");
        let original = serde_json::to_vec(&raw).unwrap();
        fs::write(&manifest, &original).unwrap();
        fs::set_permissions(&manifest, fs::Permissions::from_mode(0o600)).unwrap();
        let editor = ConfigurationEditor::open(&manifest, gateway.workspace.as_ref().unwrap(), environment, &raw).unwrap();
        let current = editor.get().unwrap();
        assert_eq!(current["agents"][0]["directory"]["selected"], Value::Null);
        let change = serde_json::from_value(json!({
            "kind": "agentDirectory", "agent": "build", "revision": current["revision"], "choice": "target"
        })).unwrap();
        assert!(matches!(editor.save(change), Err(Failure::InvalidField)));
        assert_eq!(fs::read(&manifest).unwrap(), original);
    }

    #[test]
    fn rotation_publication_requires_enrollment_and_confirms_durable_readback() {
        use crate::connectors::http::CredentialPublication::*;
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["agents", "agents/build", "workspace"] {
            let path = root.join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut raw = json!({"stateDir":root.join("agents"),"agents":[{"id":"build","config":{
            "telegram":{"enabled":true,"token":"123:old-fixture","allowedUsers":["7"]},"acp":{"command":"/bin/true"}
        }}],"privateWorkspace":{"directory":root.join("workspace"),"owner":"fixture-owner","origin":"http://127.0.0.1:8787","browserLogin":true,"agents":["build"],"telegramLiveApply":true}});
        let manifest = root.join("gateway.json");
        let write =
            |raw: &Value| std::fs::write(&manifest, serde_json::to_vec(raw).unwrap()).unwrap();
        write(&raw);
        std::fs::set_permissions(&manifest, std::fs::Permissions::from_mode(0o600)).unwrap();
        let env = BTreeMap::new();
        let initial = Gateway::load(raw.clone(), &env).unwrap();
        let policy = initial.agents[0].config["telegram"].clone();
        let editor = ConfigurationEditor::open(
            &manifest,
            initial.workspace.as_ref().unwrap(),
            env.clone(),
            &raw,
        )
        .unwrap();
        let revision = editor.get().unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            editor
                .validate_telegram_rotation("build", &revision, &policy, "123:new-fixture")
                .is_err()
        );
        raw["privateWorkspace"]["telegramCredentialWrite"] = true.into();
        write(&raw);
        let revision = editor.get().unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            editor
                .validate_telegram_rotation("build", &revision, &policy, "123:new-fixture")
                .is_err(),
            "new grant must require startup enrollment"
        );
        drop(editor);
        let enabled = Gateway::load(raw.clone(), &env).unwrap();
        let editor =
            ConfigurationEditor::open(&manifest, enabled.workspace.as_ref().unwrap(), env, &raw)
                .unwrap();
        let revision = editor.get().unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let old = std::fs::read(&manifest).unwrap();
        assert!(
            editor
                .validate_telegram_rotation("build", &revision, &policy, "123:new-fixture")
                .is_ok()
        );
        assert!(
            editor
                .validate_telegram_rotation("build", &revision, &policy, "invalid")
                .is_err()
        );
        assert_eq!(std::fs::read(&manifest).unwrap(), old);
        assert_eq!(
            editor.publish_telegram_rotation("build", "stale", &policy, "123:new-fixture"),
            Unchanged
        );
        assert_eq!(std::fs::read(&manifest).unwrap(), old);
        editor.disk.lock().unwrap().fail_next_directory_sync();
        // Rename may already have occurred when directory sync fails. A
        // subsequent confirmed fsync and exact readback is required for success.
        assert_eq!(
            editor.publish_telegram_rotation("build", &revision, &policy, "123:new-fixture"),
            Committed
        );
        let new: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        raw["agents"][0]["config"]["telegram"]["token"] = "123:new-fixture".into();
        assert_eq!(new, raw);
        assert!(
            !editor
                .get()
                .unwrap()
                .to_string()
                .contains("123:new-fixture")
        );
        assert_eq!(
            std::fs::metadata(&manifest).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let revision = editor.get().unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        raw["agents"][0]["config"]["telegram"]["token"] = "{env:PRIVATE_BOT}".into();
        write(&raw);
        assert_eq!(
            editor.publish_telegram_rotation("build", &revision, &policy, "123:third-fixture"),
            Unchanged
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&std::fs::read(&manifest).unwrap()).unwrap(),
            raw
        );
    }

    #[test]
    fn live_telegram_saved_candidate_preserves_host_enrollment_and_admission_policy() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["agents", "agents/build", "workspace"] {
            let path = root.join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut raw = json!({"stateDir":root.join("agents"),"agents":[{"id":"build","config":{
            "telegram":{"enabled":true,"token":"12345:old-fixture","allowedUsers":["123"]},
            "acp":{"command":"/bin/true"}
        }}],"privateWorkspace":{"directory":root.join("workspace"),"owner":"fixture-owner",
            "origin":"http://127.0.0.1:8787","browserLogin":true,"agents":["build"]}});
        let manifest = root.join("gateway.json");
        let write = |raw: &Value| {
            std::fs::write(&manifest, serde_json::to_vec_pretty(raw).unwrap()).unwrap()
        };
        write(&raw);
        std::fs::set_permissions(&manifest, std::fs::Permissions::from_mode(0o600)).unwrap();
        let environment = BTreeMap::new();
        let initial = Gateway::load(raw.clone(), &environment).unwrap();
        let policy = initial.agents[0].config["telegram"].clone();
        let editor = ConfigurationEditor::open(
            &manifest,
            initial.workspace.as_ref().unwrap(),
            environment.clone(),
            &raw,
        )
        .unwrap();
        let revision = editor.get().unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(matches!(
            editor.telegram_apply_candidate("build", &revision, &policy),
            Err(Failure::Unavailable)
        ));
        raw["privateWorkspace"]["telegramLiveApply"] = true.into();
        write(&raw);
        let revision = editor.get().unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(matches!(
            editor.telegram_apply_candidate("build", &revision, &policy),
            Err(Failure::Unavailable)
        ));
        drop(editor);
        let checked = Gateway::load(raw.clone(), &environment).unwrap();
        let editor = ConfigurationEditor::open(
            &manifest,
            checked.workspace.as_ref().unwrap(),
            environment,
            &raw,
        )
        .unwrap();
        let old_revision = editor.get().unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        raw["agents"][0]["config"]["telegram"]["token"] = "12345:new-fixture".into();
        write(&raw);
        let expected = editor.get().unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(matches!(
            editor.telegram_apply_candidate("build", &old_revision, &policy),
            Err(Failure::Changed)
        ));
        assert!(matches!(
            editor.telegram_apply_candidate("other", &expected, &policy),
            Err(Failure::UnknownAgent)
        ));
        let bytes = std::fs::read(&manifest).unwrap();
        assert_eq!(
            editor
                .telegram_apply_candidate("build", &expected, &policy)
                .unwrap(),
            "12345:new-fixture"
        );
        assert_eq!(std::fs::read(&manifest).unwrap(), bytes);
        raw["agents"][0]["config"]["telegram"]["allowedUsers"] = json!(["456"]);
        write(&raw);
        let changed = editor.get().unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(matches!(
            editor.telegram_apply_candidate("build", &changed, &policy),
            Err(Failure::InvalidField)
        ));
        raw["privateWorkspace"]["telegramLiveApply"] = false.into();
        write(&raw);
        let opted_out = editor.get().unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(matches!(
            editor.telegram_apply_candidate("build", &opted_out, &policy),
            Err(Failure::Unavailable)
        ));
    }

    #[test]
    fn enrolled_provider_configuration_rejects_incompatible_manifest_without_writing() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        for name in [
            "agents",
            "agents/build",
            "workspace",
            "harness-cwd",
            "harness-home",
        ] {
            let path = root.join(name);
            std::fs::create_dir(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let launcher = root.join("soulsteads-harness");
        std::fs::write(&launcher, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700)).unwrap();
        let endpoint = "http://127.0.0.1:18002/v1";
        let raw = json!({
            "stateDir":root.join("agents"),
            "agents":[{"id":"build","config":{
                "telegram":{"enabled":false,"token":"12345:fixture-only","allowedUsers":["123"]},
                "acp":{"defaultBackend":"soulsteads","backends":{"soulsteads":{
                    "command":launcher,
                    "args":["--config",root.join("harness.toml"),"--home",root.join("harness-home"),"acp"],
                    "agentHome":root.join("harness-cwd"),
                    "env":{"HARNESS_BASE_URL":endpoint},
                    "sessionDefaults":{"model":"fixture"},
                    "workspaceHarnessProvider":{"baseline":"local","selected":"local","presets":[
                        {"id":"local","baseUrl":endpoint,"model":"fixture"}
                    ]}
                }}}
            }}],
            "privateWorkspace":{"directory":root.join("workspace"),"owner":"fixture-owner",
                "origin":"http://127.0.0.1:8787","browserLogin":true,
                "agents":["build"]}
        });
        let environment = BTreeMap::new();
        let manifest = root.join("gateway.json");
        let initial = serde_json::to_vec_pretty(&raw).unwrap();
        std::fs::write(&manifest, &initial).unwrap();
        std::fs::set_permissions(&manifest, std::fs::Permissions::from_mode(0o600)).unwrap();

        let checked = Gateway::load(raw.clone(), &environment).unwrap();
        let editor = ConfigurationEditor::open(
            &manifest,
            checked.workspace.as_ref().unwrap(),
            environment.clone(),
            &raw,
        )
        .unwrap();
        let before = editor.get().unwrap();
        let expected = before["revision"].as_str().unwrap().to_owned();

        // Positive control: the same connector configuration is accepted for a
        // host-managed, non-enrolled agent. Rejection must be due to the
        // Workspace-only provider invariant, not incomplete fixture settings.
        let mut ordinary = raw.clone();
        ordinary["agents"][0]["config"]["acp"]["backends"]["soulsteads"]
            .as_object_mut()
            .unwrap()
            .remove("workspaceHarnessProvider");
        ordinary["agents"][0]["config"]["telegram"]["enabled"] = true.into();
        Gateway::load(ordinary, &environment).unwrap();

        let values = json!({"enabled":true}).as_object().unwrap().clone();
        assert!(matches!(
            editor.save(Change::Connector {
                revision: expected.clone(),
                agent: "build".into(),
                connector: "telegram".into(),
                values,
            }),
            Err(Failure::InvalidGateway)
        ));
        assert_eq!(std::fs::read(&manifest).unwrap(), initial);
        assert_eq!(editor.get().unwrap()["revision"], expected);
        assert_eq!(
            editor.get().unwrap()["agents"][0]["backends"]
                .as_array()
                .unwrap()
                .iter()
                .find(|backend| backend["id"] == "soulsteads")
                .unwrap()["harnessProvider"]["selected"],
            "local"
        );

        // An allowed, Workspace-local setting still saves normally.
        let settings = json!({"attachments.enabled":true})
            .as_object()
            .unwrap()
            .clone();
        assert!(
            editor
                .save(Change::Connector {
                    revision: expected,
                    agent: "build".into(),
                    connector: "web".into(),
                    values: settings,
                })
                .is_ok()
        );
    }

    #[test]
    fn backend_discovery_checks_effective_execute_access() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("test-agent");
        std::fs::write(&executable, "#!/bin/sh\nexit 0\n").unwrap();
        let path = Some(directory.path().as_os_str());
        let set_mode = |mode| {
            std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        set_mode(0o700);
        assert!(executable_available(&executable, None));
        assert!(executable_available(Path::new("test-agent"), path));
        assert!(!executable_available(directory.path(), None));
        set_mode(0o600);
        assert!(!executable_available(&executable, None));
        assert!(!executable_available(Path::new("test-agent"), path));
        // Root can execute regular files with any execute bit set.
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            set_mode(0o601);
            let error = std::process::Command::new(&executable)
                .status()
                .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
            assert!(!executable_available(&executable, None));
            assert!(!executable_available(Path::new("test-agent"), path));
        }
    }

    #[test]
    fn backend_choices_use_the_gateway_and_backend_search_paths() {
        let executable = std::env::current_exe().unwrap();
        let name = executable.file_name().unwrap().to_str().unwrap();
        let mut config = json!({"acp":{"backends":{"copilot":{"command":name,"args":[]}}}});
        let environment = BTreeMap::from([(
            "PATH".to_owned(),
            executable.parent().unwrap().to_str().unwrap().to_owned(),
        )]);
        assert!(valid_backend(&config, "copilot", &environment).is_ok());
        config["acp"]["backends"]["copilot"]["env"] = json!({"PATH":""});
        assert!(valid_backend(&config, "copilot", &environment).is_err());
    }
}

#[cfg(test)]
mod generated_replacement_scope_tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt,PermissionsExt};

    #[test]
    fn stopped_generated_replacement_requires_exact_review_and_fresh_credential_choice() {
        let temp = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for name in ["state","state/local","workspace","files","bin"] {
            std::fs::DirBuilder::new().mode(0o700).create(root.join(name)).unwrap();
        }
        let exe = root.join("bin/soulsteads-harness");
        std::fs::write(&exe, b"fixture only, never executed").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let search = root.join("bin").to_str().unwrap().to_owned();
        let environment = BTreeMap::from([
            ("PATH".into(), search.clone()),
            ("HARNESS_BASE_URL".into(), "http://127.0.0.1:1234/v1".into()),
            ("HARNESS_API_KEY".into(), "fixture-host-key-not-real".into()),
        ]);
        let prepared = crate::backend::harness_generated::prepare(
            &root, &exe, &search, "http://127.0.0.1:1234/v1", "wrong-model",
            crate::backend::harness_generated::ProviderKind::OpenAiCompat,
            Some("fixture-old-key-never-copy"), None,
        ).unwrap();
        let prior_profile = prepared.profile.clone();
        let acp = json!({"defaultBackend":"soulsteads","agentHome":root.join("files"),"backends":{"soulsteads":prepared.profile}});
        let mut raw = super::super::setup::manifest(&root,Some(acp),8765,None).unwrap();
        raw["privateWorkspace"]["configurationEditor"] = true.into();
        let manifest = root.join("workspace.json");
        std::fs::write(&manifest, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();
        std::fs::set_permissions(&manifest,std::fs::Permissions::from_mode(0o600)).unwrap();
        super::super::login::issue_access_key(&root.join("workspace"), false).unwrap();
        super::super::owner::issue_enrollment(&root.join("workspace")).unwrap();
        let initial = std::fs::read(&manifest).unwrap();
        let owner_bytes = std::fs::read(root.join("workspace").join("workspace-owner.json")).unwrap();
        let (view, review) = ConfigurationEditor::inspect_setup_revision(&manifest, environment.clone()).unwrap();
        assert_eq!(view["generatedModelReplacementSupported"], true);
        let state_lock = Disk::open(&root.join("state"),"sessions.json",LIMIT).unwrap();
        assert!(replace_generated_model_offline_reviewed(&manifest,environment.clone(),"openai-compat","new-model",true,review).is_err());
        drop(state_lock);
        let mut altered = environment.clone();
        altered.insert("HARNESS_BASE_URL".into(), "http://127.0.0.1:1235/v1".into());
        assert!(replace_generated_model_offline_reviewed(&manifest,altered.clone(),"openai-compat","new-model",true,review).is_err());
        let (_, altered_review) = ConfigurationEditor::inspect_setup_revision(&manifest, altered.clone()).unwrap();
        assert!(replace_generated_model_offline_reviewed(&manifest,altered,"openai-compat","new-model",true,altered_review).is_err());
        assert_eq!(std::fs::read(&manifest).unwrap(), initial);
        replace_generated_model_offline_reviewed(&manifest,environment.clone(),"openai-compat","new-model",true,review).unwrap();
        let saved = std::fs::read_to_string(&manifest).unwrap();
        assert!(!saved.contains("fixture-old-key-never-copy"));
        assert!(!saved.contains("fixture-host-key-not-real"));
        let saved: Value = serde_json::from_str(&saved).unwrap();
        let new_profile = &saved["agents"][0]["config"]["acp"]["backends"]["soulsteads"];
        assert_ne!(new_profile["args"], prior_profile["args"]);
        assert_eq!(new_profile["env"]["HARNESS_API_KEY"], "{env:HARNESS_API_KEY}");
        assert_eq!(new_profile["sessionDefaults"]["model"], "new-model");
        assert_eq!(std::fs::read(root.join("workspace").join("workspace-owner.json")).unwrap(), owner_bytes);
        assert!(!root.join("workspace/workspace.json").exists());
        assert!(replace_generated_model_offline_reviewed(&manifest,environment.clone(),"openai-compat","another-model",false,review).is_err());
        let (_, next_review) = ConfigurationEditor::inspect_setup_revision(&manifest, environment.clone()).unwrap();
        replace_generated_model_offline_reviewed(&manifest,environment,"openai-compat","another-model",false,next_review).unwrap();
        let no_key: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
        let no_key = &no_key["agents"][0]["config"]["acp"]["backends"]["soulsteads"];
        assert!(no_key["env"].get("HARNESS_API_KEY").is_none());
        assert_eq!(no_key["sessionDefaults"]["model"], "another-model");
        assert_ne!(no_key["args"], new_profile["args"]);
        assert!(Path::new(new_profile["args"][1].as_str().unwrap()).is_file());
        drop(prepared.directory);
    }

    #[test]
    fn only_exact_workspace_only_generated_profile_can_be_replaced() {
        let temp=tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir().unwrap();
        let root=temp.path().canonicalize().unwrap();
        for name in ["state","state/local","workspace","files","bin"]{std::fs::DirBuilder::new().mode(0o700).create(root.join(name)).unwrap();}
        let exe=root.join("bin/soulsteads-harness");std::fs::write(&exe,b"fixture only, never executed").unwrap();std::fs::set_permissions(&exe,std::fs::Permissions::from_mode(0o700)).unwrap();
        let path=root.join("bin").to_str().unwrap().to_owned();
        let environment=BTreeMap::from([("PATH".into(),path.clone()),("HARNESS_BASE_URL".into(),"http://127.0.0.1:1234/v1".into())]);
        let prepared=crate::backend::harness_generated::prepare(&root,&exe,&path,"http://127.0.0.1:1234/v1","fixture-model",crate::backend::harness_generated::ProviderKind::OpenAiCompat,None,None).unwrap();
        let acp=json!({"defaultBackend":"soulsteads","agentHome":root.join("files"),"backends":{"soulsteads":prepared.profile}});
        let mut raw=super::super::setup::manifest(&root,Some(acp),8765,None).unwrap();raw["privateWorkspace"]["configurationEditor"]=true.into();
        let manifest=root.join("workspace.json");std::fs::write(&manifest,serde_json::to_vec_pretty(&raw).unwrap()).unwrap();std::fs::set_permissions(&manifest,std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut checked=Gateway::load(raw.clone(),&environment).unwrap();
        let editor=ConfigurationEditor::open(&manifest,checked.workspace.as_ref().unwrap(),environment,&raw).unwrap();
        assert!(editor.model_replacement_scope(&raw,&checked,"local").is_some());
        assert!(editor.model_replacement_scope(&raw,&checked,"other").is_none());
        checked.agents[0].config["discord"]["enabled"]=true.into();
        assert!(editor.model_replacement_scope(&raw,&checked,"local").is_none());
        checked.agents[0].config["discord"]["enabled"]=false.into();
        checked.agents[0].config["agentMessaging"]["tools"]["enabled"]=true.into();
        assert!(editor.model_replacement_scope(&raw,&checked,"local").is_none());
        checked.agents[0].config["agentMessaging"]["tools"]["enabled"]=false.into();
        checked.workspace.as_mut().unwrap().network.enabled=true;
        assert!(editor.model_replacement_scope(&raw,&checked,"local").is_none());
        checked.workspace.as_mut().unwrap().network.enabled=false;
        let mut edited=raw.clone();edited["agents"][0]["config"]["acp"]["backends"]["soulsteads"]["env"]["HARNESS_API_KEY"]="host-edited".into();
        assert!(editor.model_replacement_scope(&edited,&checked,"local").is_none());
        raw["privateWorkspace"]["backendChoices"]=json!({"local":["soulsteads","codex"]});
        assert!(editor.model_replacement_scope(&raw,&checked,"local").is_none());
        drop(prepared.directory);
    }
}
