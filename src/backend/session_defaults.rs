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
    if let Some(id) = choice_to_set(&advertised, value, category, known_ids)? {
        client
            .set_option(id, value)
            .await
            .context("The backend rejected its configured session default")?;
    }
    Ok(())
}

fn choice_to_set<'a>(
    advertised: &'a [Value],
    value: &str,
    category: &str,
    known_ids: &[&str],
) -> Result<Option<&'a str>> {
    let mut options = advertised
        .iter()
        .filter_map(|entry| Some((entry, entry["id"].as_str().filter(|id| !id.is_empty())?)));
    let (option, id) = options
        .clone()
        .find(|(entry, _)| entry["category"].as_str() == Some(category))
        .or_else(|| {
            options.find(|(entry, id)| entry["category"].is_null() && known_ids.contains(id))
        })
        .context("The backend does not advertise the configured session setting")?;
    ensure!(
        supports_choice(&option["options"], value, 0),
        "The configured session value is not advertised by the backend"
    );
    Ok((option["currentValue"].as_str() != Some(value)).then_some(id))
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn categorized_option_uses_the_harness_id() {
        let options = [json!({"id":"local-engine", "category":"model",
            "currentValue":"a", "options":[{"value":"a"},{"value":"b"}]})];
        assert_eq!(
            choice_to_set(&options, "b", "model", &["model"]).unwrap(),
            Some("local-engine")
        );
        assert_eq!(
            choice_to_set(&options, "a", "model", &["model"]).unwrap(),
            None
        );
    }

    #[test]
    fn conventional_id_without_category_validates_even_a_matching_current_value() {
        let options = [json!({"id":"model", "currentValue":"old", "options":[{"value":"new"}]})];
        assert!(choice_to_set(&options, "old", "model", &["model"]).is_err());
        assert_eq!(
            choice_to_set(&options, "new", "model", &["model"]).unwrap(),
            Some("model")
        );
    }

    #[test]
    fn explicit_category_precedes_conventional_id_in_both_orders() {
        let conventional =
            json!({"id":"model", "currentValue":"old", "options":[{"value":"legacy-only"}]});
        let explicit = json!({"id":"engine-choice", "category":"model",
            "currentValue":"active", "options":[{"value":"active"},{"value":"preferred"}]});
        for options in [
            [conventional.clone(), explicit.clone()],
            [explicit, conventional],
        ] {
            assert_eq!(
                choice_to_set(&options, "preferred", "model", &["model"]).unwrap(),
                Some("engine-choice")
            );
            assert_eq!(
                choice_to_set(&options, "active", "model", &["model"]).unwrap(),
                None
            );
            assert!(choice_to_set(&options, "legacy-only", "model", &["model"]).is_err());
        }
    }
}
