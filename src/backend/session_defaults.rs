//! Optional host-approved choices applied only to a newly created session.
use super::Client;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SessionDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

impl SessionDefaults {
    pub fn read(profile: &Value) -> Result<Self> {
        let Some(values) = profile.get("sessionDefaults") else {
            return Ok(Self::default());
        };
        let parsed: Self = serde_json::from_value(values.clone())
            .map_err(|_| anyhow::anyhow!("Invalid backend session defaults"))?;
        for id in [&parsed.model, &parsed.reasoning_effort]
            .into_iter()
            .flatten()
        {
            ensure!(
                !id.is_empty()
                    && id.len() <= 128
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._:/@+-".contains(&b)),
                "Backend session defaults require a valid option ID"
            );
        }
        Ok(parsed)
    }

    pub fn save(profile: &mut Map<String, Value>, edits: Map<String, Value>) -> Result<()> {
        ensure!(!edits.is_empty(), "No session defaults supplied");
        let mut values = profile
            .get("sessionDefaults")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (key, value) in edits {
            ensure!(
                matches!(key.as_str(), "model" | "reasoningEffort"),
                "Unknown backend session default"
            );
            if value.is_null() || value.as_str() == Some("") {
                values.remove(&key);
            } else {
                values.insert(key, value);
            }
        }
        if values.is_empty() {
            profile.remove("sessionDefaults");
        } else {
            profile.insert("sessionDefaults".into(), Value::Object(values));
        }
        Self::read(&Value::Object(profile.clone()))?;
        Ok(())
    }

    pub async fn apply(&self, client: &Client) -> Result<()> {
        if let Some(value) = self.model.as_deref() {
            apply_choice(client, value, "model", &["model"]).await?;
        }
        if let Some(value) = self.reasoning_effort.as_deref() {
            apply_choice(
                client,
                value,
                "thought_level",
                &[
                    "reasoning_effort",
                    "reasoningEffort",
                    "effort",
                    "thought_level",
                ],
            )
            .await?;
        }
        Ok(())
    }
}

async fn apply_choice(
    client: &Client,
    value: &str,
    category: &str,
    known_ids: &[&str],
) -> Result<()> {
    let advertised = client.config_options().await;
    let option = advertised
        .iter()
        .find(|entry| {
            entry["category"]
                .as_str()
                .is_none_or(|reported| reported == category)
                && entry["id"]
                    .as_str()
                    .is_some_and(|id| known_ids.contains(&id))
        })
        .context("The backend does not advertise the configured session setting")?;
    let id = option["id"]
        .as_str()
        .context("The backend did not supply a session-setting ID")?;
    if option["currentValue"].as_str() == Some(value) {
        return Ok(());
    }
    ensure!(
        supports_choice(&option["options"], value, 0),
        "The configured session value is not advertised by the backend"
    );
    client
        .set_option(id, value)
        .await
        .context("The backend rejected its configured session default")?;
    Ok(())
}

fn supports_choice(choices: &Value, requested: &str, depth: u8) -> bool {
    depth < 4
        && choices.as_array().is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry["value"].as_str() == Some(requested)
                    || supports_choice(&entry["options"], requested, depth + 1)
            })
        })
}
