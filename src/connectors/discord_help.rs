//! Handle one already-provisioned Discord help command. Never registers commands.
use super::http::Platform;
use crate::{
    config::{DiscordNativeHelp, discord_channel_id},
    runtime::{Bridge, Event, append_text_command_menu},
};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{sync::Semaphore, task::JoinSet, time::Instant};

const COMMAND: &str = "messaging_help";
const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;
const CALLBACK_MS: i64 = 2_500;
const REPLAY_CAPACITY: usize = 1024;

pub(super) struct NativeHelp {
    binding: DiscordNativeHelp,
    verified_session: Option<String>,
    client: reqwest::Client,
    pending: Arc<Semaphore>,
    seen: HashMap<u64, Instant>,
}

impl NativeHelp {
    pub(super) fn new(binding: DiscordNativeHelp) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .build()?;
        Ok(Self {
            binding,
            verified_session: None,
            client,
            pending: Arc::new(Semaphore::new(8)),
            seen: HashMap::new(),
        })
    }

    pub(super) fn ready(&mut self, packet: &Value, session: &str, bot: &str) {
        self.verified_session = (packet["op"] == 0
            && !bot.is_empty()
            && packet["d"]["user"]["id"] == bot
            && packet["d"]["application"]["id"] == self.binding.application)
            .then(|| session.to_owned());
    }

    pub(super) fn session_verified(&self, session: &str) -> bool {
        self.verified_session.as_deref() == Some(session)
    }

    pub(super) fn invalidate_session(&mut self) {
        self.verified_session = None;
    }

    pub(super) fn dispatch(
        &mut self,
        payload: &Value,
        platform: &Platform,
        bridge: &Bridge,
        tasks: &mut JoinSet<()>,
    ) {
        let Some(call) = self.parse(payload, bridge) else {
            return;
        };
        let now = Instant::now();
        self.seen.retain(|_, expires| now < *expires);
        if self.seen.contains_key(&call.id) || self.seen.len() >= REPLAY_CAPACITY {
            return;
        }
        let Ok(permit) = self.pending.clone().try_acquire_owned() else {
            return;
        };
        let Ok(url) = platform.url(&format!("interactions/{}/{}/callback", call.id, call.token))
        else {
            return;
        };
        // Retain the claim even on an ambiguous delivery outcome. A new socket
        // may replay this dispatch; Discord still expects only one callback.
        self.seen.insert(call.id, now + Duration::from_secs(4));
        let client = self.client.clone();
        tasks.spawn(async move {
            let _permit = permit;
            let remaining = call.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return;
            }
            let result = client
                .post(url)
                .timeout(remaining)
                .json(&json!({"type":4,"data":{
                    "content":help_text(),"flags":64,"allowed_mentions":{"parse":[]}
                }}))
                .send()
                .await;
            // Callback URLs contain tokens. Never print the underlying error or body.
            if !result.is_ok_and(|response| response.status().is_success()) {
                eprintln!("Discord native help: callback not confirmed");
            }
        });
    }

    fn parse<'a>(&self, payload: &'a Value, bridge: &Bridge) -> Option<Call<'a>> {
        let data = &payload["d"];
        if self.verified_session.is_none()
            || payload["op"] != 0
            || payload["t"] != "INTERACTION_CREATE"
            || data["type"] != 2
            || data["application_id"] != self.binding.application
            || data["guild_id"] != self.binding.guild
            // Discord separately reports the command's registration guild.
            // A global command can be invoked in this guild but has no nested guild ID.
            || data["data"]["guild_id"] != self.binding.guild
            || data["data"]["type"] != 1
            || data["data"]["id"] != self.binding.command
            || data["data"]["name"] != COMMAND
            || !matches!(&data["data"]["options"], Value::Null)
                && !data["data"]["options"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
        {
            return None;
        }
        let user = &data["member"]["user"];
        let mut actor = Event::web(id(&user["id"])?, "");
        actor.platform = "discord".into();
        actor.room = physical_channel(data)?.into();
        actor.direct = false;
        actor.bot = user["bot"] == true;
        if !bridge.user_allowed(&actor) {
            return None;
        }
        let id = id(&data["id"])?.parse::<u64>().ok()?;
        let published = (id >> 22) as i64 + DISCORD_EPOCH_MS;
        let age = chrono::Utc::now()
            .timestamp_millis()
            .checked_sub(published)?;
        // Leave Discord a margin before its three-second callback deadline.
        // A stale dispatch cannot open a new local deadline after reconnect.
        if !(-500..CALLBACK_MS).contains(&age) {
            return None;
        }
        let deadline = Instant::now() + Duration::from_millis((CALLBACK_MS - age.max(0)) as u64);
        let token = data["token"].as_str().filter(|token| {
            !token.is_empty()
                && token.len() <= 256
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        })?;
        Some(Call {
            id,
            token,
            deadline,
        })
    }
}

struct Call<'a> {
    id: u64,
    token: &'a str,
    deadline: Instant,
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
