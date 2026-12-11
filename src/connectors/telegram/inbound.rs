use crate::{
    connectors::http::{Platform, scalar},
    runtime::{Bridge, Event},
};
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use serde_json::{Value, json};

fn utf16_boundary(text: &str, offset: u64) -> Option<usize> {
    let mut position = 0;
    for (index, character) in text.char_indices() {
        if position == offset {
            return Some(index);
        }
        position += character.len_utf16() as u64;
        if position > offset {
            return None;
        }
    }
    (position == offset).then_some(text.len())
}

fn mention_end(text: &str, entities: &Value, username: &str) -> (bool, Option<usize>) {
    if username.is_empty() {
        return (false, None);
    }
    let matches = |start: usize, end: usize| {
        text.get(start..end)
            .and_then(|token| token.strip_prefix('@'))
            .is_some_and(|name| name.eq_ignore_ascii_case(username))
            && !text
                .as_bytes()
                .get(end)
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
    };
    if let Some(entities) = entities.as_array() {
        let mut found = false;
        for entity in entities.iter().filter(|entity| entity["type"] == "mention") {
            if let Some(offset) = entity["offset"].as_u64()
                && let Some(length) = entity["length"].as_u64()
                && let Some(end_offset) = offset.checked_add(length)
                && let Some(start) = utf16_boundary(text, offset)
                && let Some(end) = utf16_boundary(text, end_offset)
                && matches(start, end)
            {
                if text[..start].trim().is_empty() {
                    return (true, Some(end));
                }
                found = true;
            }
        }
        (found, None)
    } else {
        // Preserve the leading-address fallback for entity-less messages only.
        let start = text.len() - text.trim_start().len();
        let end = start + 1 + username.len();
        let found = entities.is_null() && matches(start, end);
        (found, found.then_some(end))
    }
}

pub(crate) fn map(platform: &Platform, message: &Value) -> Option<Event> {
    let body = if message["message"].is_object() {
        &message["message"]
    } else {
        message
    };
    let mut event = Event::web("", "");
    event.platform = platform.kind.clone();
    event.direct = false;
    event.user = scalar(&body["from"]["id"]);
    event.room = scalar(&body["chat"]["id"]);
    event.id = format!("{}:{}", event.room, scalar(&body["message_id"]));
    event.reply_to = body["reply_to_message"]["message_id"]
        .as_i64()
        .map(|id| id.to_string());
    event.bot = body["from"]["is_bot"] == true || event.user == platform.bot;
    event.direct = body["chat"]["type"] == "private";
    if body["is_topic_message"] == true && body["message_thread_id"].is_number() {
        event.thread = scalar(&body["message_thread_id"]);
    }
    let (text, entities) = if let Some(text) = body["text"].as_str() {
        (text, &body["entities"])
    } else {
        (
            body["caption"].as_str().unwrap_or(""),
            &body["caption_entities"],
        )
    };
    event.text = text.trim().into();
    if let Some(word) = event.text.split_whitespace().next()
        && word.starts_with('/')
        && let Some((command, target)) = word.split_once('@')
        && (2..=33).contains(&command.len())
        && command[1..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        if platform.username.is_empty() || !target.eq_ignore_ascii_case(&platform.username) {
            return None;
        }
        let suffix = &event.text[word.len()..];
        event.text = format!("{command}{suffix}");
        event.mentioned = true;
    } else {
        let (mentioned, leading_end) = mention_end(text, entities, &platform.username);
        // A mention inside command arguments is not a bot command address.
        // Keep slash controls on the existing /command@bot or leading-address path.
        event.mentioned = mentioned && (leading_end.is_some() || !event.text.starts_with('/'));
        // Inline mentions count as addresses without rewriting the sentence.
        if let Some(end) = leading_end {
            event.text = text[end..].trim().into();
        }
    }
    if event.room.is_empty() || event.user.is_empty() || event.id.is_empty() {
        return None;
    }
    Some(event)
}

pub(crate) fn private_config_dm(update: &Value) -> bool {
    let body = &update["message"];
    let user = body["from"]["id"].as_u64().filter(|id| *id > 0);
    body["chat"]["type"] == "private"
        && body["from"]["is_bot"] == false
        && user.is_some()
        && body["chat"]["id"].as_u64() == user
        && body["sender_chat"].is_null()
        && body["business_connection_id"].is_null()
        && body["sender_business_bot"].is_null()
        && body["via_bot"].is_null()
        && body["forward_origin"].is_null()
}

pub(crate) async fn admit(
    platform: &Platform,
    bridge: &Bridge,
    message: &Value,
) -> Result<Option<Event>> {
    let Some(mut event) = map(platform, message) else {
        return Ok(None);
    };
    if bridge.reserved_config(&event) {
        return Ok(Some(event));
    }
    if !bridge.transport_admissible(&event).await {
        return Ok(None);
    }
    let body = if message["message"].is_object() {
        &message["message"]
    } else {
        message
    };
    let config = &bridge.config["telegram"];
    let context = bridge.context(&event);
    let active = bridge.has_persisted("telegram", &context)?;
    let trigger = bridge
        .env
        .get("TELEGRAM_TRIGGER")
        .map(String::as_str)
        .unwrap_or_else(|| crate::config::string(&bridge.config, "trigger"));
    let replying = config["respondToReplies"] == true
        && body["reply_to_message"]["from"]["is_bot"] == true
        && scalar(&body["reply_to_message"]["from"]["id"]) == platform.bot;
    let implicit = active
        && (replying
            || (config["respondToImplicitTopicReplies"] == true
                && config["threadIsolation"] == true
                && !event.thread.is_empty()));
    let addressed = crate::runtime::telegram_approval_control(&event)
        || event.direct
        || event.text.starts_with(trigger)
        || (event.mentioned && config["respondToMentions"] == true)
        || implicit;
    if !addressed {
        return Ok(None);
    }
    if implicit {
        event.mentioned = true;
    }
    Ok(Some(event))
}

pub(crate) async fn prepare(
    platform: &Platform,
    bridge: &Bridge,
    message: &Value,
) -> Result<Option<Event>> {
    let Some(mut event) = admit(platform, bridge, message).await? else {
        return Ok(None);
    };
    // Literal approval controls have already passed every transport and
    // Telegram admission gate; never make their broker delivery wait on media.
    if bridge.reserved_config(&event) || crate::runtime::telegram_approval_control(&event) {
        return Ok(Some(event));
    }
    let body = if message["message"].is_object() {
        &message["message"]
    } else {
        message
    };
    let config = &bridge.config["telegram"];
    let trigger = bridge
        .env
        .get("TELEGRAM_TRIGGER")
        .map(String::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| crate::config::string(&bridge.config, "trigger"));
    let query = event
        .text
        .strip_prefix(trigger)
        .map(str::trim)
        .unwrap_or(event.text.trim());
    // Cancellation is independent of media. Leave other captions (including
    // backend slash commands) subject to the normal download-failure policy.
    if query
        .split_whitespace()
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("/cancel"))
    {
        return Ok(Some(event));
    }
    if config["attachments"]["enabled"] == false {
        return Ok(Some(event));
    }
    let attachments = crate::core::attachments(body);
    let maximum = config["attachments"]["maxFileBytes"]
        .as_u64()
        .unwrap_or(20 * 1024 * 1024)
        .clamp(1, 20 * 1024 * 1024);
    let limit = config["attachments"]["maxFilesPerMessage"]
        .as_u64()
        .unwrap_or(4)
        .clamp(1, 16) as usize;
    let mut headers = Vec::new();
    for attachment in attachments.as_array().into_iter().flatten().take(limit) {
        if attachment["size"]
            .as_u64()
            .is_some_and(|size| size > maximum)
        {
            continue;
        }
        match download(platform, bridge, &event, attachment, maximum).await {
            Ok(header) => headers.push(header),
            Err(error) if is_attachment_policy_error(&error) => {}
            Err(_) => {
                platform
                    .send(
                        &event,
                        "I couldn't download your attachment, so it wasn't provided to the agent. Please try sending it again.",
                    )
                    .await?;
                return Ok(None);
            }
        }
    }
    if !headers.is_empty() && !query.starts_with('/') {
        let query = if query.is_empty() {
            "(User sent a file attachment with no message text. Use the attached tool(s) to examine it.)"
        } else {
            query
        };
        event.text = format!("{}\n\n{query}", headers.join("\n"));
        event.mentioned = true;
    }
    Ok(Some(event))
}

fn is_attachment_policy_error(error: &anyhow::Error) -> bool {
    matches!(
        error.to_string().as_str(),
        "Telegram attachment exceeds size limit"
            | "Telegram file exceeds size limit"
            | "Unsafe Telegram attachment path"
    )
}

async fn download(
    platform: &Platform,
    bridge: &Bridge,
    event: &Event,
    attachment: &Value,
    maximum: u64,
) -> Result<String> {
    let file = platform
        .api("POST", "getFile", json!({"file_id":attachment["fileId"]}))
        .await?;
    if file["file_size"]
        .as_u64()
        .is_some_and(|size| size > maximum)
    {
        bail!("Telegram attachment exceeds size limit");
    }
    let path = file["file_path"]
        .as_str()
        .context("Telegram file path missing")?;
    if path.is_empty()
        || path.len() > 2048
        || path.contains(['\\', '?', '#'])
        || path.contains('%')
        || path.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        bail!("Unsafe Telegram attachment path");
    }
    let mut url = url::Url::parse(&platform.base)?;
    url.set_path(&format!(
        "{}/file/bot{}/{}",
        url.path().trim_end_matches('/'),
        platform.token,
        path
    ));
    let response = platform
        .client()?
        .get(url)
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Telegram file transport failed"))?;
    if !response.status().is_success() {
        bail!("Telegram file download rejected");
    }
    if response.content_length().is_some_and(|size| size > maximum) {
        bail!("Telegram file exceeds size limit");
    }
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| anyhow::anyhow!("Telegram file read failed"))?;
        if bytes.len() as u64 + chunk.len() as u64 > maximum {
            bail!("Telegram file exceeds size limit");
        }
        bytes.extend_from_slice(&chunk);
    }
    let original = attachment["fileName"].as_str().unwrap_or(path);
    let extension = crate::core::extension(
        &json!(original.rsplit_once('.').map(|(_, extension)| extension)),
        "bin",
    );
    let name = format!("{}.{extension}", uuid::Uuid::new_v4());
    let uploads = bridge.working_directory(event).join("uploads");
    let destination = uploads.join(&name);
    crate::store::write_private(&destination, &bytes)?;
    Ok(format!(
        "[Attached file: {} ({}, {} bytes, {}, filename=\"{name}\")]",
        destination.to_string_lossy(),
        attachment["mimeType"]
            .as_str()
            .unwrap_or("application/octet-stream"),
        bytes.len(),
        attachment["kind"].as_str().unwrap_or("document")
    ))
}

#[cfg(test)]
mod gateway_config_tests {
    use super::*;

    #[test]
    fn telegram_config_proof_requires_an_unambiguous_private_sender() {
        let dm = serde_json::json!({
            "message": {
                "chat": {"id": 11, "type": "private"},
                "from": {"id": 11, "is_bot": false}
            }
        });
        assert!(private_config_dm(&dm));
        for (pointer, value) in [
            ("/message/chat/type", serde_json::json!("group")),
            ("/message/chat/id", serde_json::json!(12)),
            ("/message/from/is_bot", serde_json::json!(null)),
            ("/message/from/is_bot", serde_json::json!(true)),
        ] {
            let mut unsafe_dm = dm.clone();
            *unsafe_dm.pointer_mut(pointer).unwrap() = value;
            assert!(!private_config_dm(&unsafe_dm), "{pointer}");
        }
        let mut forwarded = dm;
        forwarded["message"]["forward_origin"] = serde_json::json!({"type": "user"});
        assert!(!private_config_dm(&forwarded));
    }
}
