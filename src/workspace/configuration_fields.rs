//! Allowlisted fields; credential destinations, secrets and network binding stay on the host.
use anyhow::{Result, bail, ensure};
use serde_json::{Map, Value, json};

type Field = (&'static str, &'static str, &'static str);
const TELEGRAM: &[Field] = &[
    ("enabled", "Enabled", "boolean"),
    ("allowedUsers", "Allowed users", "list"),
    ("nativeCommands", "Native slash commands", "boolean"),
    ("respondToMentions", "Respond to mentions", "boolean"),
    ("respondToReplies", "Respond to replies", "boolean"),
    (
        "respondToImplicitTopicReplies",
        "Respond to topic replies",
        "boolean",
    ),
    ("threadIsolation", "Isolate threads", "boolean"),
    ("attachments.enabled", "Allow attachments", "boolean"),
    ("attachments.maxFileBytes", "Maximum file bytes", "number"),
];
const MATRIX: &[Field] = &[
    ("enabled", "Enabled", "boolean"),
    ("allowedUsers", "Allowed users", "list"),
    ("allowedRooms", "Allowed rooms", "list"),
    ("strictAllowedRooms", "Restrict to allowed rooms", "boolean"),
    ("triggerPatterns", "Trigger prefixes", "list"),
    ("autoJoin", "Auto-join rooms", "boolean"),
    ("threadIsolation", "Isolate threads", "boolean"),
    (
        "respondToThreadReplies",
        "Respond to thread replies",
        "boolean",
    ),
    ("formatHtml", "Formatted HTML", "boolean"),
    ("encryption.enabled", "End-to-end encryption", "boolean"),
];
const MATTERMOST: &[Field] = &[
    ("enabled", "Enabled", "boolean"),
    ("teamName", "Team name", "text"),
    ("allowedUsers", "Allowed users", "list"),
    ("respondToMentions", "Respond to mentions", "boolean"),
    (
        "respondToThreadReplies",
        "Respond to thread replies",
        "boolean",
    ),
    ("threadIsolation", "Isolate threads", "boolean"),
];
const WEB: &[Field] = &[
    ("enabled", "Enabled", "boolean"),
    ("port", "Listen port", "port"),
    ("attachments.enabled", "Allow attachments", "boolean"),
    ("attachments.maxFileBytes", "Maximum file bytes", "number"),
    (
        "attachments.maxFilesPerMessage",
        "Maximum files per message",
        "number",
    ),
];

fn fields(id: &str) -> Option<(&'static [Field], Option<&'static str>)> {
    Some(match id {
        "telegram" => (TELEGRAM, Some("token")),
        "matrix" => (MATRIX, Some("accessToken")),
        "mattermost" => (MATTERMOST, Some("token")),
        "web" => (WEB, None),
        _ => return None,
    })
}

fn at<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.').try_fold(obj, |value, part| value.get(part))
}

fn safe_text(s: &str) -> bool {
    s.len() <= 1024 && !s.chars().any(char::is_control) && !s.contains("{env:")
}

fn valid(kind: &str, value: &Value) -> bool {
    match kind {
        "boolean" => value.is_boolean(),
        "text" => value.as_str().is_some_and(safe_text),
        "list" => value.as_array().is_some_and(|items| {
            items.len() <= 256
                && items.iter().all(|item| {
                    item.as_str()
                        .is_some_and(|s| !s.trim().is_empty() && safe_text(s))
                })
        }),
        "number" => value
            .as_u64()
            .is_some_and(|n| (1..=1_073_741_824).contains(&n)),
        "port" => value.as_u64().is_some_and(|n| (1024..=65535).contains(&n)),
        _ => false,
    }
}

pub(super) fn connector_cards(raw: &Value) -> Value {
    let defaults = crate::config::defaults();
    let mut result = Vec::new();
    for id in ["telegram", "matrix", "mattermost", "web"] {
        let (fields, credential) = fields(id).expect("known connector");
        let settings: Vec<_> = fields
            .iter()
            .map(|&(key, label, kind)| {
                let wire_kind = if kind == "port" { "number" } else { kind };
                let value = at(&raw[id], key)
                    .or_else(|| at(&defaults[id], key))
                    .filter(|v| valid(kind, v))
                    .cloned()
                    .unwrap_or_else(|| match wire_kind {
                        "boolean" => json!(false),
                        "list" => json!([]),
                        "text" => json!(""),
                        _ => Value::Null,
                    });
                json!({"key":key,"label":label,"kind":wire_kind,"value":value})
            })
            .collect();
        let mut card = json!({"id":id,"fields":settings});
        if let Some(key) = credential {
            card["credentialConfigured"] = json!(
                raw[id]
                    .get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
            );
        }
        result.push(card);
    }
    for id in ["slack", "discord", "whatsapp"] {
        result.push(json!({"id":id,"unavailable":"Supported in standalone mode, not in the Workspace gateway."}));
    }
    Value::Array(result)
}

pub(super) fn update_connector(
    raw: &mut Value,
    connector: &str,
    values: Map<String, Value>,
) -> Result<()> {
    let Some((fields, _)) = fields(connector) else {
        bail!("Unsupported Workspace connector");
    };
    ensure!(!values.is_empty(), "No connector settings supplied");
    for (key, value) in &values {
        let Some((_, label, kind)) = fields.iter().find(|(field, _, _)| *field == key.as_str())
        else {
            bail!("Unknown or host-managed setting");
        };
        ensure!(valid(kind, value), "Invalid value for {label}");
    }
    // A web listener enabled by this UI must not expose the standalone widget to LAN/public hosts.
    if connector == "web" && values.get("enabled").is_some_and(|v| v == true) {
        ensure!(
            raw["web"]
                .get("host")
                .is_none_or(|v| v.as_str() == Some("127.0.0.1")),
            "The web listener must be loopback"
        );
    }
    let root = raw
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("Invalid agent object"))?;
    let mut changed = root.get(connector).cloned().unwrap_or_else(|| json!({}));
    for (key, value) in values {
        let (parent, leaf) = key
            .rsplit_once('.')
            .map_or((None, key.as_str()), |(p, l)| (Some(p), l));
        let mut node = &mut changed;
        for part in parent.into_iter().flat_map(|p| p.split('.')) {
            node = node
                .as_object_mut()
                .ok_or_else(|| anyhow::anyhow!("Invalid connector object"))?
                .entry(part)
                .or_insert_with(|| json!({}));
        }
        node.as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("Invalid connector object"))?
            .insert(leaf.to_owned(), value);
    }
    root.insert(connector.to_owned(), changed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changes(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn excludes_credentials_and_preserves_host_fields() {
        let mut raw = json!({
            "matrix":{"accessToken":"sensitive","homeserver":"https://private.example",
                "encryption":{"storePath":"/private","enabled":false}},
            "telegram":{"token":"{env:PRIVATE_BOT}","ignoreChats":["ops"]},
            "acp":{"command":"/host/command"},
        });
        let cards = connector_cards(&raw).to_string();
        assert!(cards.contains("credentialConfigured"));
        for hidden in [
            "sensitive",
            "private.example",
            "PRIVATE_BOT",
            "/private",
            "/host/command",
        ] {
            assert!(!cards.contains(hidden));
        }
        let before = raw.clone();
        for edit in [
            json!({"accessToken":"new"}),
            json!({"homeserver":"https://elsewhere.example"}),
            json!({"allowAllUsers":true}),
            json!({"allowedUsers":["{env:SECRET}"]}),
        ] {
            assert!(update_connector(&mut raw, "matrix", changes(edit)).is_err());
            assert_eq!(raw, before);
        }
        update_connector(
            &mut raw,
            "matrix",
            changes(json!({"encryption.enabled":true})),
        )
        .unwrap();
        assert_eq!(
            raw["matrix"]["encryption"],
            json!({"storePath":"/private","enabled":true})
        );
        assert_eq!(raw["telegram"], before["telegram"]);
        assert_eq!(raw["acp"], before["acp"]);
    }

    #[test]
    fn cannot_expose_nonlocal_web_listener() {
        let mut raw = json!({"web":{"enabled":false,"host":"0.0.0.0"}});
        assert!(update_connector(&mut raw, "web", changes(json!({"enabled":true}))).is_err());
        assert_eq!(raw["web"]["enabled"], false);
    }
}
