//! Telegram inline keyboard transport for the runtime's opaque model choices.
use super::{Platform, outbound::model_outcome_edit_refused};
use crate::runtime::{Bridge, Event, ModelMenuButton, ModelMenuReceipt, ModelSelection};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::time::Duration;

const CALLBACK_WAIT: Duration = Duration::from_secs(2);

fn positive(value: &Value) -> Option<i64> {
    value.as_i64().filter(|id| *id > 0)
}

fn private_scope(message: &Value, bot: &str) -> Option<(i64, Option<i64>)> {
    if message["chat"]["type"] != "private"
        || message["from"]["is_bot"] != true
        || positive(&message["from"]["id"])?.to_string() != bot
    {
        return None;
    }
    let chat = positive(&message["chat"]["id"])?;
    let topic = match message.get("message_thread_id") {
        None if message["is_topic_message"] != true => None,
        Some(id) if message["is_topic_message"] == true => Some(positive(id)?),
        _ => return None,
    };
    Some((chat, topic))
}

pub(in crate::connectors) async fn send(
    platform: &Platform,
    event: &Event,
    text: &str,
    buttons: &[ModelMenuButton],
) -> Result<Option<ModelMenuReceipt>> {
    if platform.kind != "telegram" || !event.direct || event.bot {
        return Ok(None);
    }
    let chat = event
        .room
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .context("Invalid private chat")?;
    let actor = event.user.parse::<i64>().ok();
    if actor != Some(chat) {
        return Ok(None);
    }
    let incoming = event
        .id
        .strip_prefix(&format!("{chat}:"))
        .and_then(|part| part.parse::<i64>().ok())
        .filter(|id| *id > 0)
        .context("Invalid original model request")?;
    let topic = if event.thread.is_empty() {
        None
    } else {
        Some(
            event
                .thread
                .parse::<i64>()
                .ok()
                .filter(|id| *id > 0)
                .context("Invalid private chat topic")?,
        )
    };
    let rows: Vec<_> = buttons
        .iter()
        .map(|button| json!([{"text":button.label,"callback_data":button.handle}]))
        .collect();
    let markup = json!({"inline_keyboard":rows});
    let mut body = json!({
        "chat_id":chat,"text":text,"reply_parameters":{"message_id":incoming,"allow_sending_without_reply":false},
        "reply_markup":markup
    });
    if let Some(topic) = topic {
        body["message_thread_id"] = json!(topic);
    }
    let (receipt, accepted) = tokio::time::timeout(
        Duration::from_secs(5),
        platform.api_with_telegram_ack("POST", "sendMessage", body),
    )
    .await??;
    if !accepted || private_scope(&receipt, &platform.bot) != Some((chat, topic)) {
        bail!("Telegram model-menu receipt did not match the chat");
    }
    let message = positive(&receipt["message_id"])
        .filter(|id| *id != incoming)
        .context("Invalid Telegram menu receipt")?;
    if receipt["text"] != text || receipt["reply_markup"] != markup {
        // The picker is already visible but will never be armed. Replace it so
        // the user does not tap buttons that can only do nothing.
        let _ = tokio::time::timeout(
            CALLBACK_WAIT,
            platform.api(
                "POST",
                "editMessageText",
                json!({
                    "chat_id":chat,"message_id":message,
                    "text":"Model choices are unavailable. Send /model to try again.",
                    "reply_markup":{"inline_keyboard":[]}
                }),
            ),
        )
        .await;
        bail!("Telegram model-menu receipt did not match the sent picker");
    }
    Ok(Some(ModelMenuReceipt {
        installation: platform.bot.clone(),
        message: message.to_string(),
    }))
}

pub(super) async fn click(platform: &Platform, bridge: &Bridge, query: &Value) {
    let Some(id) = query["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256 && id.bytes().all(|b| b.is_ascii_graphic()))
    else {
        return;
    };
    let Some(handle) = query["data"]
        .as_str()
        .filter(|data| data.len() <= 64 && data.starts_with("sm:"))
    else {
        return;
    };
    let _ = tokio::time::timeout(
        CALLBACK_WAIT,
        platform.api(
            "POST",
            "answerCallbackQuery",
            json!({"callback_query_id":id}),
        ),
    )
    .await;
    let message = &query["message"];
    let Some((chat, topic)) = private_scope(message, &platform.bot) else {
        return;
    };
    if positive(&message["date"]).is_none() || query["from"]["is_bot"] != false {
        return;
    }
    let Some(message_id) = positive(&message["message_id"]) else {
        return;
    };
    let Some(user) = positive(&query["from"]["id"]) else {
        return;
    };
    if user != chat {
        return;
    }
    let mut actor = Event::web(&user.to_string(), "");
    actor.platform = "telegram".into();
    actor.room = chat.to_string();
    actor.thread = topic.map(|id| id.to_string()).unwrap_or_default();
    actor.direct = true;
    match bridge
        .select_chat_model(&actor, &platform.bot, &message_id.to_string(), handle)
        .await
    {
        ModelSelection::Ignored => {}
        ModelSelection::Busy => {
            // Keep the picker intact; it stays usable once the request ends.
            let mut notice = json!({
                "chat_id":chat,"text":"A request is running. Tap a model again when it finishes.",
                "reply_parameters":{"message_id":message_id,"allow_sending_without_reply":true}
            });
            if let Some(topic) = topic {
                notice["message_thread_id"] = json!(topic);
            }
            let _ = tokio::time::timeout(CALLBACK_WAIT, platform.api("POST", "sendMessage", notice))
                .await;
        }
        ModelSelection::Finished(text) => {
            let edit = tokio::time::timeout(CALLBACK_WAIT, platform.api("POST", "editMessageText", json!({
                "chat_id":chat,"message_id":message_id,"text":text,"reply_markup":{"inline_keyboard":[]}
            }))).await;
            // Fall back only on a definite refusal, not a lost reply or a
            // no-change response. This sends the result, never another setter.
            if let Ok(Err(error)) = edit
                && model_outcome_edit_refused(&error)
            {
                let mut notice = json!({
                    "chat_id":chat,"text":text,
                    "reply_parameters":{"message_id":message_id,"allow_sending_without_reply":true}
                });
                if let Some(topic) = topic {
                    notice["message_thread_id"] = json!(topic);
                }
                let _ = tokio::time::timeout(
                    CALLBACK_WAIT,
                    platform.api("POST", "sendMessage", notice),
                )
                .await;
            }
        }
    }
}
