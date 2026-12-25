//! Private, thread-local model choices over the verified Socket Mode app.
use super::{Platform, check_api_response, destination, escape, field, timestamp};
use crate::runtime::{Bridge, Event, ModelMenuButton, ModelMenuReceipt, Sink};
use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const ACTION: &str = "messaging_model_pick";
const BLOCK: &str = "messaging_model:";

fn slack_id(id: &str) -> bool {
    (2..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn installation(platform: &Platform) -> Option<String> {
    let app = platform.slack_app_id.as_deref()?;
    (!platform.slack_team.is_empty())
        .then(|| format!("{}:{app}:{}", platform.slack_team, platform.bot))
}

pub(super) fn native_model_scope(platform: &Platform, bridge: &Bridge, actor: &Event) -> bool {
    platform.slack_app_id.is_some()
        && bridge.config["slack"]["nativeModels"] == true
        && bridge.config["slack"]["threadIsolation"] == true
        && !actor.direct
        && actor.room.starts_with('C')
        && slack_id(&actor.room)
        && timestamp(&actor.thread)
        && matches!(actor.user.as_bytes().first(), Some(b'U' | b'W'))
        && slack_id(&actor.user)
        && actor.user != platform.bot
        && bridge.config["slack"]["allowedChannels"]
            .as_array()
            .is_some_and(|channels| channels.iter().any(|channel| channel == &actor.room))
        && bridge.user_allowed(actor)
}

pub(super) struct Pick {
    pub(super) actor: Event,
    pub(super) installation: String,
    pub(super) message: String,
    pub(super) handle: String,
}

pub(super) fn model_pick(platform: &Platform, bridge: &Bridge, envelope: &Value) -> Option<Pick> {
    let app = platform.slack_app_id.as_deref()?;
    let body = &envelope["payload"];
    let container = &body["container"];
    if envelope["type"] != "interactive"
        || body["type"] != "block_actions"
        || body["api_app_id"] != app
        || body["team"]["id"] != platform.slack_team
        || body["is_enterprise_install"] == true
        || body["is_ext_shared_channel"] == true
        || container["type"] != "message"
        || container["is_ephemeral"] != true
    {
        return None;
    }
    let channel = field(container, "channel_id")?;
    if body["channel"]["id"] != channel {
        return None;
    }
    let message = field(container, "message_ts").filter(|id| timestamp(id))?;
    let [action] = body["actions"].as_array()?.as_slice() else {
        return None;
    };
    if action["type"] != "static_select" || action["action_id"] != ACTION {
        return None;
    }
    // Slack can omit the message object for ephemeral actions. The block ID
    // carries the original thread; the runtime still requires the exact post
    // receipt, actor, room, thread, and one-use opaque selection to match.
    let (thread, block_nonce) = field(action, "block_id")?
        .strip_prefix(BLOCK)?
        .split_once(':')?;
    if !timestamp(thread)
        || block_nonce.len() != 32
        || !block_nonce.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    for (ptr, expected) in [
        ("/container/thread_ts", thread),
        ("/message/thread_ts", thread),
        ("/message/ts", message),
    ] {
        if body.pointer(ptr).is_some_and(|value| value != expected) {
            return None;
        }
    }
    let handle = field(&action["selected_option"], "value")
        .filter(|handle| handle.starts_with("sm:") && handle.len() <= 64 && handle.is_ascii())?;
    let mut actor = Event::web(field(&body["user"], "id")?, "");
    actor.platform = "slack".into();
    actor.direct = false;
    actor.room = channel.into();
    actor.thread = thread.into();
    let installation = installation(platform)?;
    native_model_scope(platform, bridge, &actor).then(|| Pick {
        actor,
        installation,
        message: message.into(),
        handle: handle.into(),
    })
}

pub(super) async fn model_ephemeral(
    platform: &Platform,
    actor: &Event,
    text: &str,
    buttons: Option<&[ModelMenuButton]>,
) -> Result<Value> {
    let mut body = json!({"channel":actor.room,"user":actor.user,"text":escape(text),
        "parse":"none","link_names":false,"mrkdwn":false});
    destination(&mut body, actor);
    if let Some(buttons) = buttons {
        let choices: Vec<_> = buttons
            .iter()
            .map(|choice| {
                json!({
                    "text":{"type":"plain_text","text":choice.label},"value":choice.handle
                })
            })
            .collect();
        let block_id = format!("{BLOCK}{}:{}", actor.thread, uuid::Uuid::new_v4().simple());
        body["blocks"] = json!([
            {"type":"section","text":{"type":"plain_text","text":text}},
            {"type":"actions","block_id":block_id,"elements":[
                {"type":"static_select","action_id":ACTION,
                 "placeholder":{"type":"plain_text","text":"Select a model"},"options":choices}
            ]}
        ]);
    }
    // Only the configured Slack Web API. No redirects, no retries, and no use
    // of the response_url supplied in the action payload.
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = match CLIENT.get() {
        Some(client) => client,
        None => {
            let built = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .timeout(Duration::from_secs(3))
                .build()?;
            CLIENT.get_or_init(|| built)
        }
    };
    let endpoint = "chat.postEphemeral";
    let response = platform
        .authorize(client.post(platform.url(endpoint)?).json(&body))
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("Slack private model reply not confirmed"))?;
    let status = response.status();
    let reply = crate::connectors::http::read_json(response).await?;
    check_api_response(endpoint, status, &reply)?;
    Ok(reply)
}

pub(super) struct NativeModelSink<'a> {
    pub(super) platform: &'a Platform,
    pub(super) actor: &'a Event,
    pub(super) attempted: AtomicBool,
}

#[async_trait]
impl Sink for NativeModelSink<'_> {
    async fn emit(&self, event: Value) -> Result<()> {
        if let Some(text) = field(&event, "text").or_else(|| field(&event, "message")) {
            model_ephemeral(self.platform, self.actor, text, None).await?;
        }
        Ok(())
    }

    async fn send_model_menu(
        &self,
        text: &str,
        buttons: &[ModelMenuButton],
    ) -> Result<Option<ModelMenuReceipt>> {
        let installation =
            installation(self.platform).context("Slack picker app is not verified")?;
        self.attempted.store(true, Ordering::Relaxed);
        let receipt = model_ephemeral(self.platform, self.actor, text, Some(buttons)).await?;
        let message = field(&receipt, "message_ts")
            .filter(|id| timestamp(id))
            .context("Slack picker message receipt missing")?
            .to_owned();
        Ok(Some(ModelMenuReceipt {
            installation,
            message,
        }))
    }
}
