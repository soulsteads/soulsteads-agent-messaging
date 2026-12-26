//! Inline actions for an existing, broker-owned Telegram permission request.
use super::{Platform, outbound::REPLY_TARGET_MISSING};
use crate::connectors::http::read_response_body;
use crate::runtime::{ApprovalMenuReceipt, Bridge, Event};
use anyhow::{Context, Result, bail};
use reqwest::StatusCode;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use std::time::Duration;

const ACTION_PREFIX: &str = "ap:";
const CALLBACK_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Chat {
    id: i64,
    topic: Option<i64>,
    private: bool,
}

fn positive(value: &Value) -> Option<i64> {
    value.as_i64().filter(|id| *id > 0)
}

fn bot_message(message: &Value, bot: &str) -> Option<(Chat, i64)> {
    if message["from"]["is_bot"] != true || positive(&message["from"]["id"])?.to_string() != bot {
        return None;
    }
    let id = message["chat"]["id"].as_i64()?;
    let private = match message["chat"]["type"].as_str()? {
        "private" if id > 0 => true,
        "group" | "supergroup" if id < 0 => false,
        _ => return None,
    };
    let topic = match message.get("message_thread_id") {
        None if message["is_topic_message"] != true => None,
        Some(value) if message["is_topic_message"] == true => Some(positive(value)?),
        _ => return None,
    };
    Some((
        Chat { id, topic, private },
        positive(&message["message_id"])?,
    ))
}

fn destination(event: &Event) -> Option<(Chat, i64)> {
    let id = event.room.parse::<i64>().ok()?;
    let sender = event.user.parse::<i64>().ok().filter(|id| *id > 0)?;
    if event.platform != "telegram"
        || event.bot
        || (event.direct && (id <= 0 || id != sender))
        || (!event.direct && id >= 0)
    {
        return None;
    }
    let incoming = event
        .id
        .strip_prefix(&format!("{id}:"))?
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)?;
    let topic = if event.thread.is_empty() {
        None
    } else {
        Some(
            event
                .thread
                .parse::<i64>()
                .ok()
                .filter(|topic| *topic > 0)?,
        )
    };
    Some((
        Chat {
            id,
            topic,
            private: event.direct,
        },
        incoming,
    ))
}

pub(in crate::connectors) enum Delivery {
    UseLegacyNotice,
    Typed,
    Inline(ApprovalMenuReceipt),
}

pub(in crate::connectors) async fn send(
    platform: &Platform,
    event: &Event,
    id: &str,
    text: &str,
) -> Result<Delivery> {
    // Never attach controls to a truncated preview. The existing text path
    // delivers long previews in full with the typed fallback.
    if text.encode_utf16().count() > 4096
        || platform.bot.parse::<i64>().ok().is_none_or(|id| id <= 0)
    {
        return Ok(Delivery::UseLegacyNotice);
    }
    let Some((chat, incoming)) = destination(event) else {
        return Ok(Delivery::UseLegacyNotice);
    };
    let mut body = json!({
        "chat_id":chat.id,"text":text,"link_preview_options":{"is_disabled":true}
    });
    if let Some(topic) = chat.topic {
        body["message_thread_id"] = topic.into();
    }
    let mut inline = body.clone();
    inline["reply_markup"] = json!({"inline_keyboard":[[
        {"text":"Approve once","callback_data":format!("{ACTION_PREFIX}a:{id}")},
        {"text":"Deny","callback_data":format!("{ACTION_PREFIX}d:{id}")}
    ]]});
    inline["reply_parameters"] = json!({"message_id":incoming,"allow_sending_without_reply":false});
    match send_preview(platform, chat, incoming, inline).await? {
        PreviewOutcome::Confirmed(message_id) => Ok(Delivery::Inline(ApprovalMenuReceipt {
            bot: platform.bot.clone(),
            message_id,
        })),
        PreviewOutcome::MissingParent => {
            // Telegram rejected the reply before posting. The replacement
            // uses the same literal preview and needs its own matching receipt.
            if !matches!(
                send_preview(platform, chat, incoming, body).await?,
                PreviewOutcome::Confirmed(_)
            ) {
                bail!("Telegram approval replacement was not acknowledged");
            }
            Ok(Delivery::Typed)
        }
    }
}

enum PreviewOutcome {
    Confirmed(i64),
    MissingParent,
}

// Deserialize straight from the wire: duplicate envelope fields are invalid,
// and a field present as null is not the same as an absent field.
#[derive(Deserialize)]
struct PreviewEnvelope {
    ok: bool,
    #[serde(default, deserialize_with = "present")]
    result: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    error_code: Option<Value>,
    #[serde(default, deserialize_with = "present")]
    parameters: Option<Value>,
    description: Option<String>,
}

fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

async fn send_preview(
    platform: &Platform,
    chat: Chat,
    incoming: i64,
    body: Value,
) -> Result<PreviewOutcome> {
    let text = body["text"].clone();
    let markup = body["reply_markup"].clone();
    let (status, envelope) = tokio::time::timeout(Duration::from_secs(5), async {
        // Approval writes never inherit ordinary Bot API retries or permissive
        // receipt handling. An unknown write may already have posted a preview.
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        let response = client
            .post(platform.url("sendMessage")?)
            .json(&body)
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("Telegram approval transport failed"))?;
        let status = response.status();
        if !matches!(status, StatusCode::OK | StatusCode::BAD_REQUEST) {
            bail!("Telegram approval preview was not acknowledged");
        }
        let bytes = read_response_body(response).await?;
        let envelope: PreviewEnvelope = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("Telegram approval response was malformed"))?;
        Ok((status, envelope))
    })
    .await??;
    let message = match (status, envelope) {
        (
            StatusCode::OK,
            PreviewEnvelope {
                ok: true,
                result: Some(message),
                error_code: None,
                parameters: None,
                ..
            },
        ) => message,
        (
            StatusCode::BAD_REQUEST,
            PreviewEnvelope {
                ok: false,
                result: None,
                error_code: Some(code),
                parameters: None,
                description: Some(reason),
            },
        ) if code.as_i64() == Some(400) && reason == REPLY_TARGET_MISSING => {
            return Ok(PreviewOutcome::MissingParent);
        }
        _ => bail!("Telegram approval preview was not acknowledged"),
    };
    let matched = bot_message(&message, &platform.bot)
        .filter(|(actual, id)| *actual == chat && *id != incoming);
    if message["text"] != text || message["reply_markup"] != markup {
        bail!("Telegram approval preview was not acknowledged");
    }
    let (_, message_id) =
        matched.context("Telegram approval preview receipt did not match the origin")?;
    Ok(PreviewOutcome::Confirmed(message_id))
}

pub(super) fn is_approval(query: &Value) -> bool {
    query["data"]
        .as_str()
        .is_some_and(|data| data.starts_with(ACTION_PREFIX))
}

fn selection(
    platform: &Platform,
    query: &Value,
    callback: &str,
) -> Option<(Event, Chat, ApprovalMenuReceipt, String, bool)> {
    let data = query["data"].as_str().filter(|data| data.len() <= 64)?;
    let (action, id) = data.strip_prefix(ACTION_PREFIX)?.split_once(':')?;
    let approve = match action {
        "a" => true,
        "d" => false,
        _ => return None,
    };
    if uuid::Uuid::parse_str(id).ok()?.to_string() != id || query["from"]["is_bot"] != false {
        return None;
    }
    let message = &query["message"];
    positive(&message["date"])?; // Refuse inaccessible messages.
    let (chat, message_id) = bot_message(message, &platform.bot)?;
    let sender = positive(&query["from"]["id"])?;
    if chat.private && chat.id != sender {
        return None;
    }
    let mut event = Event::web(&sender.to_string(), "");
    event.platform = "telegram".into();
    event.room = chat.id.to_string();
    event.thread = chat
        .topic
        .map(|topic| topic.to_string())
        .unwrap_or_default();
    event.direct = chat.private;
    event.id = format!("callback:{callback}");
    let receipt = ApprovalMenuReceipt {
        bot: platform.bot.clone(),
        message_id,
    };
    Some((event, chat, receipt, id.to_owned(), approve))
}

pub(super) async fn click(platform: &Platform, bridge: &Bridge, query: &Value) {
    let Some(callback) = query["id"].as_str().filter(|id| {
        !id.is_empty() && id.len() <= 256 && id.bytes().all(|byte| byte.is_ascii_graphic())
    }) else {
        return;
    };
    let decision =
        selection(platform, query, callback).filter(|(event, _, receipt, id, approve)| {
            bridge.decide_telegram_approval(event, id, *approve, receipt)
        });
    let text = if decision.is_some() {
        "Approval decision recorded."
    } else {
        "No matching pending approval for this request."
    };
    let _ = tokio::time::timeout(
        CALLBACK_WAIT,
        platform.api(
            "POST",
            "answerCallbackQuery",
            json!({"callback_query_id":callback,"text":text}),
        ),
    )
    .await;
    if let Some((_, chat, receipt, _, _)) = decision {
        // The broker has already consumed the choice. A failed edit never
        // reopens or retries the decision.
        let _ = tokio::time::timeout(CALLBACK_WAIT, platform.api("POST", "editMessageReplyMarkup", json!({
            "chat_id":chat.id,"message_id":receipt.message_id,"reply_markup":{"inline_keyboard":[]}
        }))).await;
    }
}
