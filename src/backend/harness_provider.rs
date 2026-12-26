//! Explicit host-enrolled provider choices for a dedicated native Harness backend.
//! The browser may select an existing preset, never author launch settings or a destination.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::Path};
use url::{Host, Url};

const FIELD: &str = "workspaceHarnessProvider";
const ENV: &str = "HARNESS_BASE_URL";

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Preset {
    id: String,
    base_url: String,
    model: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Catalog {
    baseline: String,
    selected: String,
    presets: Vec<Preset>,
}

fn identifier(value: &str) -> bool {
    !value.is_empty() && value.len() <= 64 &&
        value.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

pub(crate) fn valid_endpoint(value: &str) -> bool {
    if value.len() > 512 || value.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '{' | '}')) {
        return false;
    }
    let Ok(url) = Url::parse(value) else { return false; };
    let loopback = match url.host() {
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        _ => false,
    };
    url.host().is_some() && url.username().is_empty() && url.password().is_none()
        && url.query().is_none() && url.fragment().is_none()
        && (url.scheme() == "https" || (url.scheme() == "http" && loopback))
}

impl Catalog {
    fn preset(&self, id: &str) -> Result<&Preset> {
        self.presets.iter().find(|preset| preset.id == id)
            .context("Unknown native Harness provider preset")
    }

    pub(crate) fn read(profile: &Value) -> Result<Option<Self>> {
        let Some(value) = profile.get(FIELD) else { return Ok(None); };
        let catalog: Self = serde_json::from_value(value.clone())
            .map_err(|_| anyhow::anyhow!("Invalid native Harness provider catalog"))?;
        let command = profile["command"].as_str().map(Path::new);
        let args = profile["args"].as_array().context("Native Harness launch needs explicit arguments")?;
        // Do not turn this selector into a general command/environment editor.
        ensure!(command.is_some_and(|path| path.is_absolute() &&
            path.file_name().and_then(|name| name.to_str()) == Some("soulsteads-harness"))
            && args.len() == 5 && args[0] == "--config" && args[2] == "--home" && args[4] == "acp"
            && args[1].as_str().is_some_and(|value| Path::new(value).is_absolute())
            && args[3].as_str().is_some_and(|value| Path::new(value).is_absolute())
            && profile["agentHome"].as_str().is_some_and(|value| Path::new(value).is_absolute()),
            "Native Harness provider presets require an explicit dedicated native launch");
        ensure!(!catalog.presets.is_empty() && catalog.presets.len() <= 32,
            "Native Harness provider catalog must contain 1–32 presets");
        let mut ids = BTreeSet::new();
        for preset in &catalog.presets {
            ensure!(identifier(&preset.id) && ids.insert(&preset.id) && valid_endpoint(&preset.base_url),
                "Invalid native Harness provider preset");
            // Use the existing session-default ID validator; only ACP-advertised
            // models can be applied when the agent actually creates a new session.
            super::session_defaults::SessionDefaults::read(&json!({"sessionDefaults":{"model":preset.model}}))?;
        }
        catalog.preset(&catalog.baseline)?;
        let selected = catalog.preset(&catalog.selected)?;
        ensure!(profile["env"][ENV].as_str() == Some(selected.base_url.as_str())
            && profile["sessionDefaults"]["model"].as_str() == Some(selected.model.as_str()),
            "Native Harness provider preset does not match the staged launch configuration");
        Ok(Some(catalog))
    }

    pub(crate) fn view(&self) -> Value {
        // Preset names and model IDs are deliberately non-secret. The URL may
        // contain a private deployment path even though credential syntax is refused.
        json!({"selected": self.selected, "presets": self.presets.iter().map(|p|
            json!({"id":p.id,"model":p.model})).collect::<Vec<_>>()})
    }

    pub(crate) fn scope(profile: &Value) -> Result<Option<Value>> {
        if Self::read(profile)?.is_none() { return Ok(None); }
        let mut snapshot = profile.clone();
        snapshot[FIELD].as_object_mut().unwrap().remove("selected");
        snapshot["env"].as_object_mut().unwrap().remove(ENV);
        snapshot["sessionDefaults"].as_object_mut().unwrap().remove("model");
        Ok(Some(snapshot))
    }

    pub(crate) fn select(profile: &mut Value, selection: &str) -> Result<()> {
        let catalog = Self::read(profile)?.context("Native Harness provider presets are not enrolled")?;
        let selected = catalog.preset(selection)?;
        profile[FIELD]["selected"] = json!(selected.id);
        profile["env"][ENV] = json!(selected.base_url);
        profile["sessionDefaults"]["model"] = json!(selected.model);
        Self::read(profile)?;
        Ok(())
    }

    pub(crate) fn identity_suffix(profile: &Value) -> Result<String> {
        let Some(catalog) = Self::read(profile)? else { return Ok(String::new()); };
        let selected = catalog.preset(&catalog.selected)?;
        let baseline = catalog.preset(&catalog.baseline)?;
        // Preserve the legacy identity at the operator's declared baseline.
        // A different destination must not load history under that identity.
        // Same-endpoint models are defaults for NEW sessions, not rebindings.
        if selected.base_url == baseline.base_url {
            return Ok(String::new());
        }
        Ok(format!(";harness-provider-sha256:{:x}", Sha256::digest(selected.base_url.as_bytes())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Value {
        json!({
            "command":"/operator/bin/soulsteads-harness",
            "args":["--config","/operator/harness.toml","--home","/operator/harness-state","acp"],
            "agentHome":"/operator/workspace",
            "env":{"HARNESS_BASE_URL":"http://127.0.0.1:4011/v1","HARNESS_API_KEY":"{env:OWNER_KEY}"},
            "sessionDefaults":{"model":"local-small"},
            "workspaceHarnessProvider": {"baseline":"local","selected":"local","presets":[
                {"id":"local","baseUrl":"http://127.0.0.1:4011/v1","model":"local-small"},
                {"id":"local-large","baseUrl":"http://127.0.0.1:4011/v1","model":"local-large"},
                {"id":"reviewed","baseUrl":"https://router.example.invalid/v1","model":"reviewed-model"}
            ]}
        })
    }

    #[test]
    fn presets_stage_only_endpoint_and_model_and_preserve_base_identity() {
        let mut profile = profile();
        let snapshot = Catalog::scope(&profile).unwrap();
        assert_eq!(Catalog::identity_suffix(&profile).unwrap(), "");
        Catalog::select(&mut profile, "local-large").unwrap();
        assert_eq!(Catalog::identity_suffix(&profile).unwrap(), "");
        Catalog::select(&mut profile, "reviewed").unwrap();
        assert_eq!(profile["env"][ENV], "https://router.example.invalid/v1");
        assert_eq!(profile["sessionDefaults"]["model"], "reviewed-model");
        assert_eq!(profile["env"]["HARNESS_API_KEY"], "{env:OWNER_KEY}");
        assert_eq!(Catalog::scope(&profile).unwrap(), snapshot);
        assert!(Catalog::identity_suffix(&profile).unwrap().starts_with(";harness-provider-sha256:"));
        let view = Catalog::read(&profile).unwrap().unwrap().view().to_string();
        assert!(!view.contains("router.example"));
        assert!(!view.contains("OWNER_KEY"));
        assert!(!view.contains("/operator/"));
        Catalog::select(&mut profile, "local").unwrap();
        assert_eq!(Catalog::identity_suffix(&profile).unwrap(), "");
    }

    #[test]
    fn invalid_or_unenrolled_destination_is_refused_without_mutation() {
        let mut profile = profile();
        let before = profile.clone();
        assert!(Catalog::select(&mut profile, "https://unreviewed.example/v1").is_err());
        assert_eq!(profile, before);
        let mut with_userinfo = Url::parse("https://example.invalid/v1").unwrap();
        with_userinfo.set_username("fixture-user").unwrap();
        with_userinfo.set_password(Some("fixture-password")).unwrap();
        for value in ["http://external.example/v1", with_userinfo.as_str(),
            "https://example.invalid/v1?token=secret","https://example.invalid/v1#secret",
            "https://example.invalid/{env:TOKEN}"] {
            profile[FIELD]["presets"][1]["baseUrl"] = json!(value);
            assert!(Catalog::read(&profile).is_err());
        }
        let mut profile = before;
        profile["env"][ENV] = json!("http://127.0.0.1:4500/v1");
        assert!(Catalog::read(&profile).is_err());
    }
}
