//! Receive already-provisioned Discord interactions over the verified Gateway.
use super::http::Platform;
use crate::{
    config::{DiscordNativeCommand, discord_channel_id, discord_native_help, discord_native_model},
    runtime::{
        Bridge, Event, ModelMenuButton, ModelMenuReceipt, ModelSelection, Sink,
        append_text_command_menu,
    },
};
use anyhow::{Result, bail};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Semaphore, task::JoinSet, time::Instant};

const HELP: &str = "messaging_help";
const MODEL: &str = "messaging_model";
const MODEL_SELECT: &str = "messaging:model";
const EPHEMERAL: u64 = 64;
const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
const CALLBACK_MS: i64 = 2_500;
const REPLAY_CAPACITY: usize = 1_024;
const RECEIPT_CAPACITY: usize = 1_024;
const RECEIPT_AGE: Duration = Duration::from_secs(120);
const RECEIPT_MAX_BYTES: usize = 64 * 1_024;

pub(super) struct NativeInteractions {
    help: Option<DiscordNativeCommand>,
    model: Option<DiscordNativeCommand>,
    verified: Option<(String, String)>,
    client: reqwest::Client,
    pending_help: Arc<Semaphore>,
    pending_model: Arc<Semaphore>,
    seen: HashMap<u64, Instant>,
    receipts: Arc<Mutex<HashMap<String, SentPicker>>>,
}

impl NativeInteractions {
    pub(super) fn new(discord: &Value) -> Result<Option<Self>> {
        let help = discord_native_help(discord).map_err(anyhow::Error::msg)?;
        let model = discord_native_model(discord).map_err(anyhow::Error::msg)?;
        if help.is_none() && model.is_none() {
            return Ok(None);
        }
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(Some(Self {
            help,
            model,
            verified: None,
            client,
            pending_help: Arc::new(Semaphore::new(8)),
            pending_model: Arc::new(Semaphore::new(8)),
            seen: HashMap::new(),
            receipts: Arc::default(),
        }))
    }

    pub(super) fn ready(&mut self, packet: &Value, session: &str, bot: &str) {
        self.verified = None;
        if packet["op"] == 0
            && !bot.is_empty()
            && packet["d"]["user"]["id"] == bot
            && let Some(application) = id(&packet["d"]["application"]["id"])
            && [&self.help, &self.model]
                .into_iter()
                .flatten()
                .any(|binding| binding.application == application)
        {
            self.verified = Some((session.to_owned(), application.to_owned()));
        }
    }

    pub(super) fn session_verified(&self, session: &str) -> bool {
        self.verified
            .as_ref()
            .is_some_and(|(saved, _)| saved == session)
    }

    pub(super) fn invalidate_session(&mut self) {
        self.verified = None;
    }

    pub(super) fn dispatch(
        &mut self,
        payload: &Value,
        platform: &Platform,
        bridge: &Arc<Bridge>,
        tasks: &mut JoinSet<()>,
    ) {
        let Some((call, action)) = self.parse(payload, platform, bridge) else {
            return;
        };
        let now = Instant::now();
        self.seen.retain(|_, expires| now < *expires);
        if self.seen.contains_key(&call.id) {
            return;
        }
        if self.seen.len() >= REPLAY_CAPACITY {
            eprintln!("Discord native interaction dropped: replay table full");
            return;
        }
        let capacity = if matches!(action, Action::Help) {
            &self.pending_help
        } else {
            &self.pending_model
        };
        let Ok(permit) = capacity.clone().try_acquire_owned() else {
            eprintln!("Discord native interaction dropped: too many in progress");
            return;
        };
        let Ok(url) = platform.url(&format!("interactions/{}/{}/callback", call.id, call.token))
        else {
            return;
        };
        let edit = if let Action::Select {
            actor,
            installation,
            message,
            handle,
        } = &action
        {
            let Ok(url) = platform.url(&format!(
                "webhooks/{}/{}/messages/@original",
                call.application, call.token
            )) else {
                return;
            };
            // This transport guard rejects unbound clicks before acknowledgment.
            // The runtime independently validates the live session and choice.
            let mut receipts = self.receipts.lock().unwrap();
            if !receipts.get(message).is_some_and(|sent| {
                now < sent.expires
                    && sent.installation == *installation
                    && sent.actor == actor.user
                    && sent.room == actor.room
                    && sent.handles.contains(handle)
            }) {
                return;
            }
            receipts.remove(message);
            Some(url)
        } else {
            None
        };
        // A Gateway reconnect may replay this dispatch even if the callback's
        // outcome was unknown. Never send another callback for that interaction.
        self.seen.insert(call.id, now + Duration::from_secs(4));
        let callback = Callback {
            client: self.client.clone(),
            url,
            deadline: call.deadline,
            attempted: AtomicBool::new(false),
        };
        let bridge = bridge.clone();
        let receipts = self.receipts.clone();
        tasks.spawn(async move {
            let _permit = permit;
            match action {
                Action::Help => {
                    if !callback.private_text(&help_text()).await {
                        eprintln!("Discord native help: callback not confirmed");
                    }
                }
                Action::Offer {
                    actor,
                    installation,
                } => {
                    offer_picker(&bridge, &receipts, actor, installation, callback).await;
                }
                Action::Select {
                    actor,
                    installation,
                    message,
                    handle,
                } => {
                    if let Some(url) = edit {
                        select_model(
                            &bridge,
                            &actor,
                            &installation,
                            &message,
                            &handle,
                            callback,
                            url,
                        )
                        .await;
                    }
                }
            }
        });
    }

    fn parse<'a>(
        &self,
        payload: &'a Value,
        platform: &Platform,
        bridge: &Bridge,
    ) -> Option<(Call<'a>, Action)> {
        let (_, application) = self.verified.as_ref()?;
        let data = &payload["d"];
        let application = id(&data["application_id"]).filter(|id| *id == application)?;
        let guild = id(&data["guild_id"])?;
        if payload["op"] != 0 || payload["t"] != "INTERACTION_CREATE" {
            return None;
        }
        let user = &data["member"]["user"];
        let mut actor = Event::web(id(&user["id"])?, "");
        actor.platform = "discord".into();
        // MESSAGE_CREATE uses the physical thread as room and leaves Event.thread empty.
        actor.room = physical_channel(data)?.into();
        actor.direct = false;
        actor.bot = user["bot"] == true || actor.user == platform.bot;
        if !bridge.user_allowed(&actor) {
            return None;
        }
        let scope = |binding: &DiscordNativeCommand| {
            binding.application == application && binding.guild == guild
        };
        let details = &data["data"];
        let installation = || format!("{application}:{guild}");
        let action = match data["type"].as_u64()? {
            2 if details["type"] == 1
                && details["guild_id"] == guild
                && (details["options"].is_null()
                    || details["options"].as_array().is_some_and(Vec::is_empty)) =>
            {
                // The occurrence guild alone does not prove guild-local registration.
                match details["name"].as_str()? {
                    HELP if self.help.as_ref().is_some_and(|binding| {
                        scope(binding) && details["id"] == binding.command
                    }) =>
                    {
                        Action::Help
                    }
                    MODEL
                        if self.model.as_ref().is_some_and(|binding| {
                            scope(binding) && details["id"] == binding.command
                        }) =>
                    {
                        Action::Offer {
                            actor,
                            installation: installation(),
                        }
                    }
                    _ => return None,
                }
            }
            3 if self.model.as_ref().is_some_and(scope)
                && details["custom_id"] == MODEL_SELECT
                && details["component_type"] == 3 =>
            {
                let [handle] = details["values"].as_array()?.as_slice() else {
                    return None;
                };
                let handle = handle.as_str().filter(|value| select_field(value))?;
                let message = &data["message"];
                if !ephemeral_in(message, &actor.room) {
                    return None;
                }
                Action::Select {
                    actor,
                    installation: installation(),
                    message: id(&message["id"])?.to_owned(),
                    handle: handle.to_owned(),
                }
            }
            _ => return None,
        };
        let id = id(&data["id"])?.parse::<u64>().ok()?;
        let published = (id >> 22) as i64 + DISCORD_EPOCH_MS;
        let age = chrono::Utc::now()
            .timestamp_millis()
            .checked_sub(published)?;
        // Leave a margin before Discord's three-second deadline, including on replay.
        if !(-500..CALLBACK_MS).contains(&age) {
            return None;
        }
        let deadline = Instant::now() + Duration::from_millis((CALLBACK_MS - age.max(0)) as u64);
        let token = data["token"].as_str().filter(|token| {
            !token.is_empty()
                && token.len() <= 256
                && !matches!(*token, "." | "..")
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        })?;
        Some((
            Call {
                id,
                token,
                deadline,
                application,
            },
            action,
        ))
    }
}

struct Call<'a> {
    id: u64,
    token: &'a str,
    deadline: Instant,
    application: &'a str,
}

enum Action {
    Help,
    Offer {
        actor: Event,
        installation: String,
    },
    Select {
        actor: Event,
        installation: String,
        message: String,
        handle: String,
    },
}

struct SentPicker {
    actor: String,
    room: String,
    installation: String,
    handles: Vec<String>,
    expires: Instant,
}

async fn offer_picker(
    bridge: &Bridge,
    receipts: &Mutex<HashMap<String, SentPicker>>,
    actor: Event,
    installation: String,
    callback: Callback,
) {
    let sink = PickerSink {
        callback,
        installation,
        room: &actor.room,
        receipt: Mutex::new(None),
    };
    if bridge.offer_chat_model(&actor, &sink).await {
        // Only publish the transport claim once the runtime has armed its receipt.
        if let Some((message, handles)) = sink.receipt.into_inner().unwrap() {
            let mut receipts = receipts.lock().unwrap();
            let now = Instant::now();
            receipts.retain(|_, sent| now < sent.expires);
            if receipts.len() < RECEIPT_CAPACITY {
                receipts.insert(
                    message,
                    SentPicker {
                        actor: actor.user,
                        room: actor.room.clone(),
                        installation: sink.installation,
                        handles,
                        expires: now + RECEIPT_AGE,
                    },
                );
            }
        }
    } else if !sink.callback.attempted.load(Ordering::Relaxed)
        && !sink
            .callback
            .private_text(
                "No live model choices for this conversation. Use !model for text controls.",
            )
            .await
    {
        // Never replace an attempted menu callback: it may have been delivered.
        eprintln!("Discord native model: callback not confirmed");
    }
}

async fn select_model(
    bridge: &Bridge,
    actor: &Event,
    installation: &str,
    message: &str,
    handle: &str,
    callback: Callback,
    edit_url: String,
) {
    // Type 6 acknowledges the exact ephemeral component before waiting for ACP.
    if !callback
        .send(json!({"type":6}), false)
        .await
        .is_some_and(|r| r.status() == reqwest::StatusCode::NO_CONTENT)
    {
        eprintln!("Discord native model: component acknowledgment not confirmed");
        return;
    }
    let text = match bridge
        .select_chat_model(actor, installation, message, handle)
        .await
    {
        ModelSelection::Finished(text) => text,
        ModelSelection::Busy => {
            "A request is running here. Open /messaging_model again when it finishes.".into()
        }
        // Discord already matched and consumed this private receipt. A newer
        // picker or changed session can leave its message visible but inactive.
        ModelSelection::Ignored => {
            "Model menu is no longer active. Open /messaging_model again.".into()
        }
    };
    // After type 6, @original is the existing ephemeral message. Never send a follow-up.
    let result = callback
        .client
        .patch(edit_url)
        .timeout(Duration::from_secs(5))
        .json(&json!({"content":text,"components":[],"allowed_mentions":{"parse":[]}}))
        .send()
        .await;
    if !result.is_ok_and(|r| r.status().is_success()) {
        eprintln!("Discord native model: private result edit not confirmed");
    }
}

struct Callback {
    client: reqwest::Client,
    url: String,
    deadline: Instant,
    attempted: AtomicBool,
}

impl Callback {
    async fn send(&self, body: Value, receipt: bool) -> Option<reqwest::Response> {
        if self.attempted.swap(true, Ordering::Relaxed) {
            return None;
        }
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let mut request = self.client.post(&self.url).timeout(remaining);
        if receipt {
            request = request.query(&[("with_response", "true")]);
        }
        // URLs contain interaction tokens: do not surface errors or response bodies.
        request
            .json(&body)
            .send()
            .await
            .ok()
            .filter(|r| r.status().is_success())
    }

    async fn private_text(&self, text: &str) -> bool {
        self.send(json!({"type":4,"data":{"content":text,"flags":EPHEMERAL,"allowed_mentions":{"parse":[]}}}), false)
            .await.is_some()
    }
}

struct PickerSink<'a> {
    callback: Callback,
    installation: String,
    room: &'a str,
    receipt: Mutex<Option<(String, Vec<String>)>>,
}

#[async_trait]
impl Sink for PickerSink<'_> {
    async fn emit(&self, _: Value) -> Result<()> {
        bail!("Discord native model only sends private interaction responses")
    }

    async fn send_model_menu(
        &self,
        text: &str,
        buttons: &[ModelMenuButton],
    ) -> Result<Option<ModelMenuReceipt>> {
        if !(1..=25).contains(&buttons.len())
            || text.encode_utf16().count() > 2_000
            || buttons
                .iter()
                .any(|b| !select_field(&b.label) || !select_field(&b.handle))
        {
            return Ok(None);
        }
        let options: Vec<_> = buttons
            .iter()
            .map(|b| json!({"label":b.label,"value":b.handle}))
            .collect();
        let response = self.callback.send(json!({"type":4,"data":{
            "content":text,"flags":EPHEMERAL,"allowed_mentions":{"parse":[]},
            "components":[{"type":1,"components":[{
                "type":3,"custom_id":MODEL_SELECT,"min_values":1,"max_values":1,"options":options
            }]}]
        }}), true).await;
        let Some(message) = model_receipt(response, self.room).await else {
            eprintln!("Discord native model: picker receipt not confirmed");
            return Ok(None);
        };
        *self.receipt.lock().unwrap() = Some((
            message.clone(),
            buttons.iter().map(|b| b.handle.clone()).collect(),
        ));
        Ok(Some(ModelMenuReceipt {
            installation: self.installation.clone(),
            message,
        }))
    }
}

async fn model_receipt(response: Option<reqwest::Response>, room: &str) -> Option<String> {
    let mut response = response.filter(|r| r.status() == reqwest::StatusCode::OK)?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > RECEIPT_MAX_BYTES - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let callback: Value = serde_json::from_slice(&bytes).ok()?;
    let message = &callback["resource"]["message"];
    if callback["resource"]["type"] != 4 || !ephemeral_in(message, room) {
        return None;
    }
    id(&message["id"]).map(str::to_owned)
}

fn ephemeral_in(message: &Value, room: &str) -> bool {
    message["channel_id"] == room
        && message["flags"]
            .as_u64()
            .is_some_and(|flags| flags & EPHEMERAL != 0)
}

fn select_field(text: &str) -> bool {
    !text.is_empty() && text.encode_utf16().count() <= 100 && !text.chars().any(char::is_control)
}

fn id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| discord_channel_id(id))
}

fn physical_channel(data: &Value) -> Option<&str> {
    let flat = match &data["channel_id"] {
        Value::Null => None,
        value => Some(id(value)?),
    };
    let nested = match &data["channel"] {
        Value::Null => None,
        value => Some(id(&value["id"])?),
    };
    if let (Some(a), Some(b)) = (flat, nested)
        && a != b
    {
        return None;
    }
    flat.or(nested)
}

fn help_text() -> String {
    let mut help =
        "Agent Messaging commands. Mention the bot to use them in this conversation.".to_owned();
    append_text_command_menu(&mut help);
    help
}
