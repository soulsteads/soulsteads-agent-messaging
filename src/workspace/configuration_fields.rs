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
    (
        "attachments.maxFilesPerMessage",
        "Maximum files per message",
        "number",
    ),
    ("ignoreChats", "Ignored chats", "list"),
    ("ignoreUsers", "Ignored users", "list"),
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
    ("ignoreRooms", "Ignored rooms", "list"),
    ("ignoreUsers", "Ignored users", "list"),
    (
        "respondToAllMessages",
        "Respond to all admitted messages",
        "boolean",
    ),
    ("formatHtml", "Formatted HTML", "boolean"),
    ("encryption.enabled", "End-to-end encryption", "boolean"),
];
const MATTERMOST: &[Field] = &[
    ("enabled", "Enabled", "boolean"),
    ("teamName", "Team name", "text"),
    ("ignoreChannels", "Ignored channels", "list"),
    ("ignoreUsers", "Ignored users", "list"),
    (
        "respondToAllMessages",
        "Respond to all admitted messages",
        "boolean",
    ),
    ("allowedUsers", "Allowed users", "list"),
    ("respondToMentions", "Respond to mentions", "boolean"),
    (
        "respondToThreadReplies",
        "Respond to thread replies",
        "boolean",
    ),
    ("threadIsolation", "Isolate threads", "boolean"),
];
const SLACK: &[Field] = &[
    ("enabled", "Enabled", "boolean"),
    ("allowedUsers", "Allowed users", "list"),
    ("allowDirectMessages", "Allow direct messages", "boolean"),
    ("allowedChannels", "Allowed channels (optional)", "list"),
    ("ignoreUsers", "Ignored users", "list"),
    (
        "respondToAllMessages",
        "Respond to all admitted messages",
        "boolean",
    ),
    (
        "respondToThreadReplies",
        "Respond to thread replies",
        "boolean",
    ),
    ("threadIsolation", "Isolate threads", "boolean"),
];
const DISCORD: &[Field] = &[
    ("enabled", "Enabled", "boolean"),
    ("allowedUsers", "Allowed users", "list"),
];
const WHATSAPP: &[Field] = &[
    ("enabled", "Enabled", "boolean"),
    ("allowedUsers", "Allowed users", "list"),
    ("respondToOthers", "Respond to other users", "boolean"),
];
const WEB: &[Field] = &[
    ("attachments.enabled", "Allow attachments", "boolean"),
    ("attachments.maxFileBytes", "Maximum file bytes", "number"),
    (
        "attachments.maxFilesPerMessage",
        "Maximum files per message",
        "number",
    ),
];

fn fields(id: &str) -> Option<(&'static [Field], &'static [&'static str])> {
    Some(match id {
        "telegram" => (TELEGRAM, &["token"]),
        "matrix" => (MATRIX, &["accessToken"]),
        "mattermost" => (MATTERMOST, &["token"]),
        "slack" => (SLACK, &["botToken", "appToken"]),
        "discord" => (DISCORD, &["botToken"]),
        "whatsapp" if cfg!(feature = "platform-sdks") => (WHATSAPP, &[]),
        "web" => (WEB, &[]),
        _ => return None,
    })
}

fn endpoint_configured(value: &Value) -> bool {
    value
        .as_str()
        .filter(|s| !s.contains("{env:"))
        .is_some_and(|s| {
            url::Url::parse(s).is_ok_and(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
        })
}

/// A credential destination must be explicitly declared by the host, not
/// inferred from an effective default (notably Matrix's matrix.org default).
pub(super) fn explicitly_configured_server(raw: &Value, effective: &Value, id: &str) -> bool {
    let key = match id {
        "matrix" => "homeserver",
        "mattermost" => "url",
        _ => return false,
    };
    raw[id][key].as_str().is_some_and(|value| !value.trim().is_empty())
        && endpoint_configured(&effective[id][key])
}

fn setup_requirements(id: &str, raw: &Value, effective: &Value) -> Vec<Value> {
    if id == "web" {
        return Vec::new();
    }
    let connector = &effective[id];
    let mut requirements = vec![json!({
        "key":"allowedUsers","label":"Allowed users or explicit host allow-all policy",
        "configured": connector["allowAllUsers"] == true || connector["allowedUsers"].as_array().is_some_and(|users|
            users.iter().any(|user| user.as_str().is_some_and(|s| !s.trim().is_empty() && !s.contains("{env:")))),
        "hostManaged": connector["allowAllUsers"] == true
    })];
    match id {
        "matrix" => requirements.push(json!({"key":"homeserver","label":"Homeserver URL","configured":explicitly_configured_server(raw, effective, id),"hostManaged":true})),
        "mattermost" => requirements.push(json!({"key":"url","label":"Mattermost server URL","configured":explicitly_configured_server(raw, effective, id),"hostManaged":true})),
        _ => {}
    }
    requirements
}

fn credential_label(key: &str) -> &'static str {
    match key {
        "token" => "Bot token",
        "accessToken" => "Access token",
        "botToken" => "Bot token",
        "appToken" => "App-level token",
        _ => "Credential",
    }
}

fn setup_guidance(id: &str) -> &'static str {
    match id {
        "telegram" => {
            "Create or select a Telegram bot and enroll its bot token on the host. Set the allowed users before enabling."
        }
        "matrix" => {
            "Enroll the Matrix homeserver and gateway access token on the host. Messaging resolves the account and device from that token. Review allowed users and rooms before enabling."
        }
        "mattermost" => {
            "Enroll the Mattermost server URL and bot token on the host. Team name is optional; review allowed users before enabling."
        }
        "slack" => {
            "Enroll both the bot token and app-level Socket Mode token on the host. Review allowed users before enabling."
        }
        "discord" => {
            "Enroll the Discord bot token on the host. Review allowed users and the optional host-managed channel-ID restriction before enabling."
        }
        "whatsapp" => {
            "WhatsApp uses account pairing, not an API key. Pair on the host after enabling; this screen cannot verify pairing."
        }
        "web" => {
            "This is the private browser Workspace, not an external bot. Its access key is managed separately."
        }
        _ => "Review the connector setup on the host.",
    }
}

fn at<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.').try_fold(obj, |value, part| value.get(part))
}

fn safe_text(s: &str) -> bool {
    s.len() <= 1024 && !s.chars().any(char::is_control) && !s.contains("{env:")
}

/// Fixed diagnostic: never include host-controlled field names or values.
#[derive(Debug)]
pub(super) struct AttachmentRangeError(pub &'static str);
impl std::fmt::Display for AttachmentRangeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.0)
    }
}
impl std::error::Error for AttachmentRangeError {}

struct AttachmentRange {
    max: u64,
    error: &'static str,
    help: &'static str,
}

fn attachment_range(connector: &str, key: &str) -> Option<AttachmentRange> {
    use crate::media::{
        TELEGRAM_MAX_ATTACHMENT_BYTES, TELEGRAM_MAX_ATTACHMENT_FILES,
        WORKSPACE_MAX_ATTACHMENT_BYTES, WORKSPACE_MAX_ATTACHMENT_FILES,
    };
    Some(match (connector, key) {
        ("web", "attachments.maxFileBytes") => AttachmentRange {
            max: WORKSPACE_MAX_ATTACHMENT_BYTES as u64,
            error: "Workspace image size must be a whole number from 1 to 5242880 bytes (5 MiB).",
            help: "Configured per-image ceiling: 1 to 5242880 bytes (5 MiB). The selected backend can impose lower per-image and combined-byte limits; the composer shows its current limits.",
        },
        ("web", "attachments.maxFilesPerMessage") => AttachmentRange {
            max: WORKSPACE_MAX_ATTACHMENT_FILES as u64,
            error: "Workspace images per message must be a whole number from 1 to 4.",
            help: "Configured ceiling: 1 to 4 images per message. The selected backend's combined-byte budget also applies.",
        },
        ("telegram", "attachments.maxFileBytes") => AttachmentRange {
            max: TELEGRAM_MAX_ATTACHMENT_BYTES,
            error: "Telegram attachment size must be a whole number from 1 to 20971520 bytes (20 MiB).",
            help: "Configured per-file ceiling: 1 to 20971520 bytes (20 MiB). The connector or provider may reject individual attachments.",
        },
        ("telegram", "attachments.maxFilesPerMessage") => AttachmentRange {
            max: TELEGRAM_MAX_ATTACHMENT_FILES,
            error: "Telegram attachments per message must be a whole number from 1 to 16.",
            help: "Configured ceiling: 1 to 16 attachments per message; Telegram and the backend may impose additional limits.",
        },
        _ => return None,
    })
}

const COOLDOWN_HELP: &str = "Wait between admitted messages for this agent. Default: 5 seconds. Enter 0 to disable only this local interval; active-turn, access, capacity, and service/provider limits still apply. Restart Messaging to apply.";
const COOLDOWN_RANGE_ERROR: &str = "Message cooldown must be a whole number from 0 to 600 seconds.";
const COOLDOWN_HOST_ERROR: &str = "Message cooldown is managed on the host; the editor does not replace nonnumeric settings or references.";

fn cooldown_host_managed(raw: &Value) -> bool {
    raw.get("rateLimitSeconds").is_some_and(|value| !value.is_number())
}

pub(super) fn cooldown_view(raw: &Value, effective: &Value) -> Value {
    let mut field = json!({
        "key":"seconds","label":"Message cooldown (seconds)","kind":"number",
        "min":0,"max":crate::config::MAX_MESSAGE_COOLDOWN_SECONDS,
        "help":COOLDOWN_HELP,
    });
    if cooldown_host_managed(raw) || !effective["rateLimitSeconds"].is_number() {
        field["hostManaged"] = true.into();
        field["help"] = COOLDOWN_HOST_ERROR.into();
        return field;
    }
    let value = &effective["rateLimitSeconds"];
    field["value"] = value.clone();
    if value.as_u64().is_none_or(|n| n > crate::config::MAX_MESSAGE_COOLDOWN_SECONDS) {
        field["savedOutsideRange"] = true.into();
        field["help"] = format!("{COOLDOWN_HELP} Existing saved value is outside the whole-second editor range; it is retained until explicitly changed. The Workspace interval is bounded to 0–600 seconds.").into();
    }
    field
}

/// The stopped CLI and active loopback editor share one bounded field.
/// Non-numeric legacy settings and host references are not overwritten.
pub(super) fn update_cooldown(raw: &mut Value, seconds: Value) -> std::result::Result<(), &'static str> {
    if cooldown_host_managed(raw) {
        return Err(COOLDOWN_HOST_ERROR);
    }
    if !seconds.as_u64().is_some_and(|n| n <= crate::config::MAX_MESSAGE_COOLDOWN_SECONDS) {
        return Err(COOLDOWN_RANGE_ERROR);
    }
    let config = raw.as_object_mut().ok_or(COOLDOWN_HOST_ERROR)?;
    config.insert("rateLimitSeconds".into(), seconds);
    Ok(())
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
        _ => false,
    }
}

fn host_managed_list(connector: &Value, key: &str, kind: &str) -> bool {
    kind == "list"
        && at(connector, key)
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.as_str().is_some_and(|value| value.contains("{env:")))
            })
}

pub(super) fn connector_cards(raw: &Value, effective: &Value) -> Value {
    let defaults = crate::config::defaults();
    let mut result = Vec::new();
    for id in [
        "telegram",
        "matrix",
        "mattermost",
        "slack",
        "discord",
        "whatsapp",
        "web",
    ] {
        let Some((fields, credential)) = fields(id) else {
            result.push(
                json!({"id":id,"unavailable":"This build does not include WhatsApp support.","setupGuidance":setup_guidance(id),"connectionVerified":false}),
            );
            continue;
        };
        let settings: Vec<_> = fields
            .iter()
            .map(|&(key, label, kind)| {
                if host_managed_list(&raw[id], key, kind) || key == "allowedUsers" && effective[id]["allowAllUsers"] == true {
                    return json!({"key":key,"label":label,"kind":kind,"hostManaged":true});
                }
                let value = at(&raw[id], key)
                    .or_else(|| at(&defaults[id], key))
                    .filter(|v| valid(kind, v))
                    .cloned()
                    .unwrap_or_else(|| match kind {
                        "boolean" if id == "slack" && key == "allowDirectMessages" => json!(true),
                        "boolean" => json!(false),
                        "list" => json!([]),
                        "text" => json!(""),
                        _ => Value::Null,
                    });
                let mut field = json!({"key":key,"label":label,"kind":kind,"value":value});
                if let Some(range) = attachment_range(id, key) {
                    field["min"] = json!(1);
                    field["max"] = json!(range.max);
                    let mut help = range.help.to_owned();
                    // Do not silently rewrite a legacy or host-authored value.
                    // Preserve its previous safe readback, and describe the
                    // actual runtime clamp separately from saved configuration.
                    if at(&raw[id], key).and_then(Value::as_u64)
                        .is_some_and(|saved| saved > range.max || saved == 0)
                    {
                        help.push_str(" Existing saved values outside this range are retained until edited. Runtime limits still apply.");
                        field["savedOutsideRange"] = json!(true);
                    }
                    field["help"] = json!(help);
                }
                field
            })
            .collect();
        let mut card = json!({"id":id,"fields":settings,"setupGuidance":setup_guidance(id),
            "connectionVerified":false});
        if !credential.is_empty() {
            let requirements: Vec<_> = credential
                .iter()
                .map(|key| {
                    let configured = effective[id]
                        .get(*key)
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty() && !s.contains("{env:"));
                    json!({"key":key,"label":credential_label(key),"configured":configured})
                })
                .collect();
            card["credentialConfigured"] =
                json!(requirements.iter().all(|item| item["configured"] == true));
            card["credentialRequirements"] = json!(requirements);
        }
        let requirements = setup_requirements(id, raw, effective);
        let prerequisites = requirements.iter().all(|row| row["configured"] == true);
        card["setupRequirements"] = json!(requirements);
        card["setupConfigured"] =
            json!(prerequisites && card["credentialConfigured"].as_bool().unwrap_or(true));
        card["usesPairing"] = json!(id == "whatsapp");
        if id == "matrix" && !cfg!(feature = "platform-sdks") {
            card["unavailable"] = json!("This build does not include Matrix support.");
        }
        // Inspecting a manifest alone must never claim a live connection.
        card["liveStatus"] = json!({"state":"not_checked","connectionVerified":false});
        result.push(card);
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
    ensure!(
        !values.contains_key("allowedUsers") || raw[connector]["allowAllUsers"] != true,
        "The host explicitly admits all users; change that host policy before setting a restricted list"
    );
    for (key, value) in &values {
        let Some((_, label, kind)) = fields.iter().find(|(field, _, _)| *field == key.as_str())
        else {
            bail!("Unknown or host-managed setting");
        };
        ensure!(
            !host_managed_list(&raw[connector], key, kind),
            "Unknown or host-managed setting"
        );
        if let Some(range) = attachment_range(connector, key)
            && !value.as_u64().is_some_and(|value| (1..=range.max).contains(&value))
        {
            return Err(AttachmentRangeError(range.error).into());
        }
        ensure!(valid(kind, value), "Invalid value for {label}");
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

/// Local host-managed fields; an explicitly enrolled browser credential
/// editor may reuse the same validator with allow_server_urls=false, which
/// never grants endpoint, path or policy authority.
pub(super) fn update_host_connector(
    config: &mut Value,
    connector: &str,
    details: Map<String, Value>,
    allow_server_urls: bool,
) -> Result<()> {
    let (_, credentials) = fields(connector).ok_or_else(|| anyhow::anyhow!("Unknown connector"))?;
    ensure!(!details.is_empty(), "No host fields supplied");
    let mut section = config.get(connector).cloned().unwrap_or_else(|| json!({}));
    let object = section
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("Invalid connector"))?;
    for (key, value) in details {
        let is_server_url = matches!(
            (connector, key.as_str()),
            ("matrix", "homeserver") | ("mattermost", "url")
        );
        ensure!(
            credentials.contains(&key.as_str()) || allow_server_urls && is_server_url,
            "Unknown host-managed connector field"
        );
        let text = value
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("Connector fields must be strings"))?;
        ensure!(
            !text.is_empty()
                && text.len() <= 4096
                && !text.chars().any(|c| c.is_whitespace() || c.is_control()),
            "Connector field is empty or invalid"
        );
        if is_server_url {
            let url =
                url::Url::parse(text).map_err(|_| anyhow::anyhow!("Invalid connector URL"))?;
            ensure!(
                matches!(url.scheme(), "http" | "https")
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none(),
                "Use an HTTP(S) server URL without credentials, query, or fragment"
            );
        }
        object.insert(key, value);
    }
    config
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("Invalid agent"))?
        .insert(connector.to_owned(), section);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_cooldown_bounds_and_host_references_are_shared() {
        let defaults = crate::config::defaults();
        let mut raw = json!({"acp":{"defaultBackend":"codex"}});
        let initial = raw.clone();
        let metadata = cooldown_view(&raw, &defaults);
        assert_eq!(metadata["value"], crate::config::DEFAULT_MESSAGE_COOLDOWN_SECONDS);
        assert_eq!(metadata["max"], crate::config::MAX_MESSAGE_COOLDOWN_SECONDS);
        for invalid in [json!(-1), json!(601), json!(1.5), json!("10"), json!(null)] {
            assert!(update_cooldown(&mut raw, invalid).is_err());
            assert_eq!(raw, initial);
        }
        update_cooldown(&mut raw, json!(0)).unwrap();
        update_cooldown(&mut raw, json!(600)).unwrap();
        assert_eq!(raw["rateLimitSeconds"], 600);
        assert_eq!(raw["acp"], initial["acp"]);
        let mut legacy = json!({"rateLimitSeconds":900});
        let metadata = cooldown_view(&legacy, &legacy);
        assert_eq!(metadata["savedOutsideRange"], true);
        assert_eq!(metadata["value"], 900);
        update_cooldown(&mut legacy, json!(10)).unwrap();
        let mut managed = json!({"rateLimitSeconds":"{env:PRIVATE_RATE}"});
        let unchanged = managed.clone();
        let metadata = cooldown_view(&managed, &managed);
        assert_eq!(metadata["hostManaged"], true);
        assert!(!metadata.to_string().contains("PRIVATE_RATE"));
        assert!(update_cooldown(&mut managed, json!(10)).is_err());
        assert_eq!(managed, unchanged);
    }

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
        let effective = crate::config::normalize(raw.clone(), &Default::default()).unwrap();
        let response = connector_cards(&raw, &effective);
        let telegram = response
            .as_array()
            .unwrap()
            .iter()
            .find(|card| card["id"] == "telegram")
            .unwrap();
        assert_eq!(
            telegram["credentialConfigured"], false,
            "Unresolved environment reference is not a credential"
        );
        let cards = response.to_string();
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
    fn complete_saved_setup_is_not_live_and_missing_server_or_admission_is_flagged() {
        let homeserver = "https://private.example";
        let raw = json!({
            "telegram":{"token":"123:fixture-token","allowedUsers":["1"]},
            "matrix":{"homeserver":homeserver,"accessToken":"private-matrix-token","allowedUsers":["@user:example"]},
            "mattermost":{"token":"private-mm-token","allowedUsers":["1"]},
            "slack":{"botToken":"private-slack-bot","appToken":"private-slack-app"},
            "discord":{"botToken":"private-discord-token","allowedUsers":["2"]}
        });
        let effective = crate::config::normalize(raw.clone(), &Default::default()).unwrap();
        let cards = connector_cards(&raw, &effective);
        let card = |id: &str| {
            cards
                .as_array()
                .unwrap()
                .iter()
                .find(|card| card["id"] == id)
                .unwrap()
        };
        for id in ["telegram", "matrix", "discord"] {
            assert_eq!(card(id)["setupConfigured"], true);
            assert_eq!(card(id)["liveStatus"]["state"], "not_checked");
            assert_eq!(card(id)["connectionVerified"], false);
        }
        assert_eq!(card("mattermost")["setupConfigured"], false);
        assert_eq!(card("slack")["setupConfigured"], false);
        assert!(
            card("mattermost")["setupRequirements"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["key"] == "url" && r["configured"] == false && r["hostManaged"] == true)
        );
        assert!(
            card("slack")["setupRequirements"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["key"] == "allowedUsers" && r["configured"] == false)
        );
        let output = cards.to_string();
        for secret in [
            "private.example",
            "fixture-token",
            "private-matrix-token",
            "private-mm-token",
            "private-slack-bot",
            "private-slack-app",
            "private-discord-token",
        ] {
            assert!(!output.contains(secret));
        }
        if cfg!(feature = "platform-sdks") {
            assert_eq!(card("whatsapp")["usesPairing"], true);
            assert_eq!(card("whatsapp")["connectionVerified"], false);
        }
    }

    #[test]
    fn slack_reports_individual_credential_presence_without_values() {
        let raw =
            json!({"slack":{"botToken":"synthetic-private-bot","appToken":"{env:PRIVATE_APP}"}});
        let effective = crate::config::normalize(raw.clone(), &Default::default()).unwrap();
        let cards = connector_cards(&raw, &effective);
        let slack = cards
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "slack")
            .unwrap();
        assert_eq!(slack["credentialConfigured"], false);
        assert_eq!(slack["connectionVerified"], false);
        assert_eq!(
            slack["credentialRequirements"],
            json!([
                {"key":"botToken","label":"Bot token","configured":true},
                {"key":"appToken","label":"App-level token","configured":false}
            ])
        );
        assert!(!cards.to_string().contains("synthetic-private-bot"));
        assert!(!cards.to_string().contains("PRIVATE_APP"));
    }

    #[test]
    fn mixed_environment_allowlist_is_host_managed_and_preserved() {
        let mut raw = json!({"telegram":{"allowedUsers":["owner","{env:HOST_USER}"]}});
        let initial = raw["telegram"]["allowedUsers"].clone();
        let cards = connector_cards(&raw, &raw);
        let fields = cards[0]["fields"].as_array().unwrap();
        let field = fields
            .iter()
            .find(|entry| entry["key"] == "allowedUsers")
            .unwrap();
        assert_eq!(field["hostManaged"], true);
        assert!(field.get("value").is_none());
        assert!(!cards.to_string().contains("HOST_USER"));
        assert!(
            update_connector(
                &mut raw,
                "telegram",
                changes(json!({"allowedUsers":["another"]})),
            )
            .is_err()
        );
        update_connector(&mut raw, "telegram", changes(json!({"enabled":true}))).unwrap();
        assert_eq!(raw["telegram"]["allowedUsers"], initial);
    }

    #[test]
    fn attachment_ranges_preserve_existing_values_and_reject_new_oversized_edits() {
        let mut raw = json!({
            "web": {"attachments":{"enabled":true,"maxFilesPerMessage":5,"maxFileBytes":6291456}},
            "telegram": {"attachments":{"enabled":true,"maxFilesPerMessage":17,"maxFileBytes":22020096}}
        });
        let before = raw.clone();
        let effective = crate::config::normalize(raw.clone(), &Default::default()).unwrap();
        let cards = connector_cards(&raw, &effective);
        let limits = |id: &str, key: &str| {
            cards.as_array().unwrap().iter().find(|card| card["id"] == id).unwrap()["fields"]
                .as_array().unwrap().iter().find(|field| field["key"] == key).unwrap()
        };
        for (id, key, saved, cap) in [
            ("web", "attachments.maxFilesPerMessage", 5, 4),
            ("web", "attachments.maxFileBytes", 6291456, 5242880),
            ("telegram", "attachments.maxFilesPerMessage", 17, 16),
            ("telegram", "attachments.maxFileBytes", 22020096, 20971520),
        ] {
            let field = limits(id, key);
            assert_eq!(field["value"], saved);
            assert_eq!(field["min"], 1);
            assert_eq!(field["max"], cap);
            assert_eq!(field["savedOutsideRange"], true);
            for invalid in [json!(0), json!(cap + 1), json!(1.5)] {
                let error = update_connector(
                    &mut raw, id, Map::from_iter([(key.into(), invalid)]),
                ).unwrap_err();
                assert!(error.downcast_ref::<AttachmentRangeError>().is_some());
                assert_eq!(raw, before);
            }
        }
        // Unrelated edits may not rewrite a grandfathered numeric value.
        update_connector(&mut raw, "web", changes(json!({"attachments.enabled":false}))).unwrap();
        assert_eq!(raw["web"]["attachments"]["maxFilesPerMessage"], 5);
        assert_eq!(raw["web"]["attachments"]["maxFileBytes"], 6291456);
        update_connector(&mut raw, "web",
            changes(json!({"attachments.maxFilesPerMessage":4,"attachments.maxFileBytes":5242880}))).unwrap();
        assert_eq!(raw["web"]["attachments"]["maxFilesPerMessage"], 4);
        assert_eq!(raw["web"]["attachments"]["maxFileBytes"], 5242880);
        assert_eq!(raw["telegram"], before["telegram"]);
        update_connector(&mut raw, "telegram",
            changes(json!({"attachments.maxFilesPerMessage":16,"attachments.maxFileBytes":20971520}))).unwrap();
    }

    #[test]
    fn web_chat_settings_cannot_enable_or_rebind_the_legacy_widget() {
        let mut raw = json!({"web":{"enabled":false,"host":"127.0.0.1","port":3005}});
        let before = raw.clone();
        for edit in [
            json!({"enabled":true}),
            json!({"port":3006}),
            json!({"host":"0.0.0.0"}),
        ] {
            assert!(update_connector(&mut raw, "web", changes(edit)).is_err());
            assert_eq!(raw, before);
        }
        update_connector(
            &mut raw,
            "web",
            changes(json!({"attachments.enabled":true})),
        )
        .unwrap();
        assert_eq!(raw["web"]["attachments"]["enabled"], true);
        assert_eq!(raw["web"]["enabled"], false);
        assert_eq!(raw["web"]["port"], 3005);
    }
}
