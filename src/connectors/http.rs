use super::slack;
use crate::runtime::{Bridge, Event, Sink};
use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use soulsteads_chat_connector::{
    Error as ConnectorError,
    telegram::{Telegram, TelegramReadiness as ConnectorTelegramReadiness},
};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Mutex, Semaphore, mpsc, watch};
use unicode_segmentation::UnicodeSegmentation;

const MATTERMOST_REPLY_LIMIT: usize = 3900;

struct MattermostTyping {
    room: String,
    root: String,
    active: std::sync::Weak<()>,
}

impl MattermostTyping {
    fn frame(&self, seq: u64) -> Option<Value> {
        self.active.upgrade()?;
        Some(
            json!({"action":"user_typing","seq":seq,"data":{"channel_id":self.room,"parent_id":self.root}}),
        )
    }
}

#[derive(Clone, Copy)]
enum DiscordGatewayPhase {
    Discovery,
    Upgrade,
    Hello,
    Identify,
    Resume,
    Ready,
}

impl DiscordGatewayPhase {
    fn label(self) -> &'static str {
        match self {
            Self::Discovery => "discovery",
            Self::Upgrade => "websocket_upgrade",
            Self::Hello => "waiting_for_hello",
            Self::Identify => "waiting_for_ready",
            Self::Resume => "waiting_for_resumed",
            Self::Ready => "ready",
        }
    }
}

fn invalidate_discord_session(
    session_id: &mut String,
    sequence: &mut Value,
    interactions: Option<&mut super::discord_help::NativeInteractions>,
) {
    session_id.clear();
    *sequence = Value::Null;
    if let Some(help) = interactions {
        // Retain interaction claims independent of the Gateway session.
        help.invalidate_session();
    }
}

fn discord_gateway_address(discovered: &str) -> Result<String> {
    let mut url =
        url::Url::parse(discovered).map_err(|_| anyhow::anyhow!("Invalid Discord Gateway URL"))?;
    if !matches!(url.scheme(), "ws" | "wss")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        bail!("Invalid Discord Gateway URL");
    }
    // The WebSocket handshake requires an origin-form target. A query on a
    // bare authority (without the slash) is rejected by Discord.
    if url.path().is_empty() {
        url.set_path("/");
    }
    let query: Vec<_> = url
        .query_pairs()
        .filter(|(key, _)| key != "v" && key != "encoding")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    url.query_pairs_mut()
        .clear()
        .extend_pairs(query)
        .append_pair("v", "10")
        .append_pair("encoding", "json");
    Ok(url.into())
}

#[derive(Debug)]
enum SocketConnectFailure {
    Http(u16),
    Transport,
    Tls,
    Protocol,
}

impl std::fmt::Display for SocketConnectFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(status) => write!(f, "WebSocket upgrade rejected (HTTP {status})"),
            Self::Transport => f.write_str("WebSocket transport connection failed"),
            Self::Tls => f.write_str("WebSocket TLS handshake failed"),
            Self::Protocol => f.write_str("WebSocket protocol handshake failed"),
        }
    }
}
impl std::error::Error for SocketConnectFailure {}

#[derive(Debug)]
struct DiscordHeartbeatAckTimeout;

impl std::fmt::Display for DiscordHeartbeatAckTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("heartbeat ACK not received")
    }
}

impl std::error::Error for DiscordHeartbeatAckTimeout {}

#[derive(Clone)]
pub struct Platform {
    pub kind: String,
    pub base: String,
    pub token: String,
    pub bot: String,
    pub username: String,
    pub slack_team: String,
    pub(super) slack_app_id: Option<String>,
}

pub use crate::connectors::telegram::Readiness as TelegramReadiness;

/// Test a saved token only against Telegram's official API. No caller-supplied
/// endpoint, credential echo or consuming startup operation is accepted.
pub async fn test_telegram_readiness(token: &str) -> TelegramReadiness {
    if token.is_empty() {
        return TelegramReadiness::MissingCredential;
    }
    let Some(client) = telegram_readiness_client(token) else {
        return TelegramReadiness::CredentialOrConnectionFailed;
    };
    classify_telegram_readiness(client.check_readiness().await)
}

// Preserve the existing digit-only credential format and signed positive
// identity range. Connector's tighter secret-length and identity binding
// requirements are deliberately fail-closed; saved configuration is untouched.
fn telegram_readiness_client(token: &str) -> Option<Telegram> {
    if !valid_telegram_token(token)
        || !token
            .split_once(':')
            .is_some_and(|(id, _)| id.parse::<i64>().is_ok_and(|id| id > 0))
    {
        return None;
    }
    Telegram::new(token).ok()
}

fn classify_telegram_readiness(
    result: std::result::Result<ConnectorTelegramReadiness, ConnectorError>,
) -> TelegramReadiness {
    match result {
        Ok(ConnectorTelegramReadiness::PollingReady) => TelegramReadiness::VerifiedForPolling,
        Ok(ConnectorTelegramReadiness::ActiveWebhook) => TelegramReadiness::WebhookConflict,
        _ => TelegramReadiness::CredentialOrConnectionFailed,
    }
}

// Fixed Telegram credential path syntax; never send a path-shaped token.
pub(crate) fn valid_telegram_token(token: &str) -> bool {
    token.len() <= 512
        && token.split_once(':').is_some_and(|(id, key)| {
            !id.is_empty()
                && id.bytes().all(|b| b.is_ascii_digit())
                && !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

pub use crate::connectors::telegram::{
    ApplyOutcome as TelegramApplyOutcome, Control as TelegramControl,
    ControlReceiver as TelegramControlReceiver, ControlStatus as TelegramControlStatus,
    CredentialPublication, control_channel as telegram_control_channel,
};

pub fn telegram_control_supported(bridge: &Bridge) -> Result<bool> {
    crate::connectors::telegram::control_supported(bridge)
}

impl Platform {
    async fn admit(&self, bridge: &Bridge, message: &Value) -> Result<Option<Event>> {
        if self.kind == "telegram" {
            return crate::connectors::telegram::inbound::admit(self, bridge, message).await;
        }
        let Some(mut event) = self.map(message) else {
            return Ok(None);
        };
        if self.kind == "slack" {
            return slack::prepare(bridge, event).await;
        }
        if self.kind == "discord" {
            // Check access before queueing, but let Bridge::handle own the
            // cooldown so eligible users still receive the rate-limit reply.
            return Ok(bridge.user_allowed(&event).then_some(event));
        }
        if self.kind == "mattermost" {
            let config = &bridge.config["mattermost"];
            let channels = config.get("allowedChannels");
            let permitted = channels.is_some_and(|channels| {
                channels.as_array().is_some_and(|channels| {
                    !channels.is_empty()
                        && channels
                            .iter()
                            .all(|channel| channel.as_str().is_some_and(|id| !id.is_empty()))
                        && channels
                            .iter()
                            .any(|channel| channel.as_str() == Some(event.room.as_str()))
                })
            });
            if !permitted {
                return Ok(None);
            }
            let body: Value = match message["data"]["post"].as_str() {
                Some(text) => serde_json::from_str(text)?,
                None => message["data"]["post"].clone(),
            };
            if config["respondToMentions"] == false && event.mentioned {
                event.text = body["message"].as_str().unwrap_or("").trim().into();
                event.mentioned = false;
            }
            let trigger = bridge
                .env
                .get("MATTERMOST_TRIGGER")
                .map(String::as_str)
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| crate::config::string(&bridge.config, "trigger"));
            let implicit = config["threadIsolation"] == true
                && config["respondToThreadReplies"] == true
                && body["root_id"]
                    .as_str()
                    .is_some_and(|root| !root.is_empty())
                && bridge
                    .has_active_session("mattermost", &bridge.context(&event))
                    .await?;
            if (event.text.trim().is_empty()
                && super::mattermost_attachment::file_ids(&body).is_none())
                || !(event.direct
                    || event.mentioned
                    || config["respondToAllMessages"] == true
                    || (!trigger.is_empty() && event.text.trim().starts_with(trigger))
                    || implicit)
            {
                return Ok(None);
            }
        }
        if !bridge.transport_admissible(&event).await {
            return Ok(None);
        }
        Ok(Some(event))
    }
    pub async fn prepare(&self, bridge: &Bridge, message: &Value) -> Result<Option<Event>> {
        if self.kind == "telegram" {
            return crate::connectors::telegram::inbound::prepare(self, bridge, message).await;
        }
        self.admit(bridge, message).await
    }
    pub fn new(kind: &str, base: &str, token: &str, bot: &str, username: &str) -> Self {
        Self {
            kind: kind.into(),
            base: base.into(),
            token: token.into(),
            bot: bot.into(),
            username: username.into(),
            slack_team: String::new(),
            slack_app_id: None,
        }
    }
    pub(super) fn url(&self, endpoint: &str) -> Result<String> {
        let mut base = url::Url::parse(&self.base).context("Invalid connector base URL")?;
        if !["http", "https"].contains(&base.scheme())
            || !base.username().is_empty()
            || base.password().is_some()
        {
            bail!("Invalid connector base URL");
        }
        let prefix = match self.kind.as_str() {
            "mattermost" => "api/v4".into(),
            "discord" => "api/v10".into(),
            "slack" => "api".into(),
            "telegram" => format!("bot{}", self.token),
            _ => bail!("Unknown HTTP connector"),
        };
        base.set_path(&format!(
            "{}/{}/{}",
            base.path().trim_end_matches('/'),
            prefix,
            endpoint.trim_start_matches('/')
        ));
        Ok(base.to_string())
    }
    pub(super) fn client(&self) -> Result<reqwest::Client> {
        Ok(reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(40))
            .build()?)
    }
    pub(super) fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.kind == "discord" {
            request.header("Authorization", format!("Bot {}", self.token))
        } else if self.kind == "telegram" {
            request
        } else {
            request.bearer_auth(&self.token)
        }
    }
    pub async fn api(&self, method: &str, endpoint: &str, body: Value) -> Result<Value> {
        self.api_with_telegram_ack(method, endpoint, body)
            .await
            .map(|(value, _)| value)
    }

    // Keep the permissive transport result separate from receipt evidence.
    pub(super) async fn api_with_telegram_ack(
        &self,
        method: &str,
        endpoint: &str,
        body: Value,
    ) -> Result<(Value, bool)> {
        let client = self.client()?;
        let url = self.url(endpoint)?;
        for attempt in 0..6 {
            let request = client.request(reqwest::Method::from_bytes(method.as_bytes())?, &url);
            let request = if method == "GET" {
                if body.is_object() {
                    request.query(&body)
                } else {
                    request
                }
            } else if self.kind == "slack" && endpoint == "files.getUploadURLExternal" {
                request.form(&body)
            } else if self.kind == "slack" && body.is_null() {
                request
            } else {
                request.json(&body)
            };
            let response = self
                .authorize(request)
                .send()
                .await
                .map_err(|_| anyhow::anyhow!("{} transport request failed", self.kind))?;
            let status = response.status();
            if self.kind == "discord" && endpoint == "gateway/bot" {
                eprintln!("Discord Gateway: discovery HTTP {}", status.as_u16());
            }
            let retry_header = response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<f64>().ok());
            let value = match read_json(response).await {
                Ok(value) => value,
                // A Telegram proxy can explicitly rate-limit the request with
                // a valid Retry-After but without a Bot API JSON envelope.
                Err(_)
                    if matches!(self.kind.as_str(), "telegram" | "slack")
                        && status == reqwest::StatusCode::TOO_MANY_REQUESTS
                        && retry_header.is_some_and(|delay| delay.is_finite() && delay >= 0.0) =>
                {
                    Value::Null
                }
                Err(error) => return Err(error),
            };
            if status.as_u16() == 429 || value["error_code"] == 429 {
                if attempt == 5 {
                    bail!("{} rate-limit retries exhausted (429)", self.kind);
                }
                let delay = value["parameters"]["retry_after"].as_f64().or(retry_header);
                tokio::time::sleep(Duration::from_millis(retry_delay(delay))).await;
                continue;
            }
            if self.kind == "slack" {
                slack::check_api_response(endpoint, status, &value)?;
            } else if !status.is_success() || value["ok"] == false {
                if self.kind == "telegram"
                    && let Some(error) =
                        crate::connectors::telegram::outbound::classify_api_rejection(
                            method,
                            endpoint,
                            status.as_u16(),
                            &value,
                        )
                {
                    return Err(error);
                }
                bail!("{} API rejected request ({})", self.kind, status.as_u16());
            }
            return Ok(if self.kind == "telegram" {
                (value["result"].clone(), value["ok"] == true)
            } else {
                (value, false)
            });
        }
        bail!("Connector retry exhausted")
    }
    pub fn map(&self, message: &Value) -> Option<Event> {
        if self.kind == "telegram" {
            return crate::connectors::telegram::inbound::map(self, message);
        }
        if self.kind == "slack" {
            return slack::map(self, message);
        }
        let mut event = Event::web("", "");
        event.platform = self.kind.clone();
        event.direct = false;
        match self.kind.as_str() {
            "mattermost" => {
                if message["event"] != "posted" {
                    return None;
                }
                let body: Value = if let Some(text) = message["data"]["post"].as_str() {
                    serde_json::from_str(text).ok()?
                } else {
                    message["data"]["post"].clone()
                };
                if body["type"].as_str().is_some_and(|kind| !kind.is_empty()) {
                    return None;
                }
                event.room = body["channel_id"].as_str()?.into();
                event.user = body["user_id"].as_str()?.into();
                let post_id = body["id"].as_str().filter(|id| !id.is_empty())?;
                event.id = format!("{}:{post_id}", event.room);
                event.thread = body["root_id"]
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .unwrap_or_else(|| body["id"].as_str().unwrap_or(""))
                    .into();
                event.text = body["message"].as_str().unwrap_or("").trim().into();
                event.bot = event.user == self.bot;
                event.direct = message["data"]["channel_type"] == "D";
                let mention = format!("@{}", self.username);
                if !self.username.is_empty() && event.text.starts_with(&mention) {
                    event.text = event.text[mention.len()..].trim().into();
                    event.mentioned = true;
                }
            }
            "discord" => {
                if message["t"] != "MESSAGE_CREATE" {
                    return None;
                }
                let body = &message["d"];
                event.room = scalar(&body["channel_id"]);
                // Discord threads have their own channel ID on MESSAGE_CREATE.
                // A DM has no guild ID; it cannot match a guild-only policy.
                event.direct = !body["guild_id"]
                    .as_str()
                    .is_some_and(crate::config::discord_channel_id);
                event.user = scalar(&body["author"]["id"]);
                event.id = scalar(&body["id"]);
                event.bot = body["author"]["bot"] == true || event.user == self.bot;
                event.text = body["content"].as_str().unwrap_or("").trim().into();
                for mention in [format!("<@{}>", self.bot), format!("<@!{}>", self.bot)] {
                    if !self.bot.is_empty() && event.text.starts_with(&mention) {
                        event.text = event.text[mention.len()..].trim().into();
                        event.mentioned = true;
                        break;
                    }
                }
            }
            _ => return None,
        }
        if event.room.is_empty() || event.user.is_empty() || event.id.is_empty() {
            return None;
        }
        Some(event)
    }
    pub async fn send(&self, event: &Event, text: &str) -> Result<String> {
        if self.kind == "telegram" {
            return crate::connectors::telegram::outbound::send(self, event, text).await;
        }
        if self.kind == "slack" {
            return slack::send(self, event, text).await;
        }
        let limit = match self.kind.as_str() {
            "discord" => 1900,
            _ => 3900,
        };
        let mut last = String::new();
        let chunks = if self.kind == "discord" {
            super::markdown_split::split_markdown(text, limit)
        } else if self.kind == "mattermost" {
            split_mattermost_reply(text)
        } else {
            split(text, limit)
        };
        for text in chunks {
            let (endpoint, body) = match self.kind.as_str() {
                "mattermost" => (
                    "posts".into(),
                    json!({"channel_id":event.room,"root_id":event.thread,"message":text}),
                ),

                "discord" => (
                    format!("channels/{}/messages", segment(&event.room)),
                    json!({"content":text,"flags":4,"message_reference":{"message_id":event.id},"allowed_mentions":{"parse":[]}}),
                ),
                _ => bail!("Unknown connector"),
            };
            let response = self.api("POST", &endpoint, body).await?;
            last = scalar(&response["id"]);
        }
        Ok(last)
    }
    pub async fn edit(&self, event: &Event, id: &str, text: &str) -> Result<()> {
        if self.kind == "telegram" {
            return crate::connectors::telegram::outbound::edit(self, event, id, text).await;
        }
        if self.kind == "slack" {
            return slack::edit(self, event, id, text).await;
        }
        let (method, endpoint, body) = match self.kind.as_str() {
            "mattermost" => (
                "PUT",
                format!("posts/{}/patch", segment(id)),
                json!({"message":text}),
            ),
            "discord" => (
                "PATCH",
                format!("channels/{}/messages/{}", segment(&event.room), segment(id)),
                json!({"content":text,"allowed_mentions":{"parse":[]}}),
            ),
            _ => bail!("Unknown connector"),
        };
        self.api(method, &endpoint, body).await?;
        Ok(())
    }
    async fn send_activity(&self, event: &Event, text: &str, threaded: bool) -> Result<String> {
        if self.kind == "telegram" {
            return crate::connectors::telegram::outbound::send_activity(self, event, text).await;
        }
        if self.kind == "slack" {
            return slack::send(self, event, &slack::activity_text(text)).await;
        }
        let (endpoint, body) = match self.kind.as_str() {
            "mattermost" => {
                let mut body = json!({"channel_id":event.room,"message":text});
                if threaded {
                    body["root_id"] = event.thread.clone().into();
                }
                ("posts".to_owned(), body)
            }
            "discord" => (
                format!("channels/{}/messages", segment(&event.room)),
                json!({"content":text,"allowed_mentions":{"parse":[]}}),
            ),

            _ => bail!("Unknown connector"),
        };
        let result = self.api("POST", &endpoint, body).await?;
        Ok(scalar(&result["id"]))
    }
    pub(super) async fn upload_multipart<F>(
        &self,
        client: &reqwest::Client,
        endpoint: &str,
        name: &str,
        mime: Option<&str>,
        bytes: Vec<u8>,
        form: F,
    ) -> Result<Value>
    where
        F: Fn(reqwest::multipart::Part) -> reqwest::multipart::Form,
    {
        for attempt in 0..6 {
            let mut part =
                reqwest::multipart::Part::bytes(bytes.clone()).file_name(name.to_owned());
            if let Some(mime) = mime {
                part = part.mime_str(mime).context("Invalid upload media type")?;
            }
            let response = self
                .authorize(client.post(self.url(endpoint)?).multipart(form(part)))
                .send()
                .await
                .map_err(|_| anyhow::anyhow!("Upload transport failed"))?;
            let status = response.status();
            let response = read_json(response).await?;
            if status.as_u16() == 429 || response["error_code"] == 429 {
                if attempt == 5 {
                    bail!("Upload rate-limit retries exhausted");
                }
                tokio::time::sleep(Duration::from_millis(retry_delay(
                    response["parameters"]["retry_after"].as_f64(),
                )))
                .await;
                continue;
            }
            if !status.is_success() || response["ok"] == false {
                bail!("Upload rejected");
            }
            return Ok(response);
        }
        bail!("Upload retry exhausted")
    }
    pub async fn upload(&self, event: &Event, name: &str, bytes: Vec<u8>) -> Result<()> {
        self.upload_media(event, name, None, bytes).await
    }

    async fn upload_media(
        &self,
        event: &Event,
        name: &str,
        mime: Option<&str>,
        bytes: Vec<u8>,
    ) -> Result<()> {
        if bytes.len() > 20 * 1024 * 1024 || name.len() > 256 || name.contains(['/', '\\']) {
            bail!("Invalid upload");
        }
        if self.kind == "telegram" {
            return crate::connectors::telegram::outbound::upload(self, event, name, bytes).await;
        }
        if self.kind == "slack" {
            return slack::upload(self, event, name, bytes).await;
        }
        let client = self.client()?;
        let endpoint = match self.kind.as_str() {
            "mattermost" => "files".into(),
            "discord" => format!("channels/{}/messages", segment(&event.room)),
            _ => bail!("Unknown upload connector"),
        };
        // Mattermost uses the upload filename extension to classify previews.
        // The agent's alt text is a caption, not necessarily a filename.
        let image_mime = mime
            .filter(|_| self.kind == "mattermost")
            .and_then(mattermost_image_type);
        let filename = image_mime.map(|(_, extension)| mattermost_image_filename(name, extension));
        let response = self
            .upload_multipart(
                &client,
                &endpoint,
                filename.as_deref().unwrap_or(name),
                image_mime.map(|(mime, _)| mime),
                bytes,
                |part| {
                    match self.kind.as_str() {
                        "mattermost" => reqwest::multipart::Form::new()
                            .text("channel_id", event.room.clone())
                            .part("files", part),
                        "discord" => {
                            let mut payload = json!({
                                "allowed_mentions": {"parse": []},
                                "attachments": [{"id": 0, "filename": name}],
                            });
                            if !event.id.is_empty() {
                                // If the prompt was deleted before the file was ready,
                                // Discord can still post the attachment without a reply.
                                payload["message_reference"] = json!({
                                    "message_id": event.id,
                                    "fail_if_not_exists": false,
                                });
                            }
                            reqwest::multipart::Form::new()
                                .text("payload_json", payload.to_string())
                                .part("files[0]", part)
                        }
                        _ => unreachable!("Telegram uploads dispatch before shared HTTP multipart"),
                    }
                },
            )
            .await?;
        if self.kind == "mattermost" {
            self.api("POST","posts",json!({"channel_id":event.room,"root_id":event.thread,"message":name,"file_ids":response["file_infos"].as_array().into_iter().flatten().map(|file|file["id"].clone()).collect::<Vec<_>>()})).await?;
        }
        Ok(())
    }
    pub async fn run(self, bridge: Arc<Bridge>, shutdown: watch::Receiver<bool>) -> Result<()> {
        self.identify()
            .await?
            .run_identified(bridge, shutdown)
            .await
    }

    pub async fn identify(self) -> Result<Self> {
        self.identify_with_gateway_app(false).await
    }

    /// Bind the app socket to the same Slack application as the gateway bot.
    pub async fn identify_gateway_slack(self) -> Result<Self> {
        ensure!(self.kind == "slack", "Slack connector required");
        self.identify_with_gateway_app(true).await
    }

    async fn identify_with_gateway_app(mut self, verify_app: bool) -> Result<Self> {
        let identity = self
            .api(
                if matches!(self.kind.as_str(), "slack" | "telegram") {
                    "POST"
                } else {
                    "GET"
                },
                match self.kind.as_str() {
                    "telegram" => "getMe",
                    "slack" => "auth.test",
                    "mattermost" => "users/me",
                    _ => "users/@me",
                },
                json!({}),
            )
            .await?;
        self.bot = scalar(if self.kind == "slack" {
            &identity["user_id"]
        } else {
            &identity["id"]
        });
        self.username = scalar(&identity["username"]);
        if self.kind == "slack" {
            self.slack_team = identity["team_id"].as_str().unwrap_or_default().into();
            if self.bot.is_empty() || self.slack_team.is_empty() {
                bail!("Slack auth.test missing bot user or workspace ID");
            }
        }
        if verify_app {
            let bot = identity["bot_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .context("Slack auth.test missing bot ID")?;
            let response = self
                .api("GET", "bots.info", json!({"bot":bot}))
                .await
                .context("Slack gateway requires bots.info (users:read) to verify its app")?;
            ensure!(
                response["bot"]["id"].as_str() == Some(bot),
                "Slack bot information did not match"
            );
            let app = response["bot"]["app_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .context("Slack bots.info missing app ID")?;
            self.slack_app_id = Some(app.to_owned());
        }
        Ok(self)
    }

    pub async fn run_slack_with_app_token(
        self,
        bridge: Arc<Bridge>,
        shutdown: watch::Receiver<bool>,
        app_token: String,
    ) -> Result<()> {
        ensure!(
            self.kind == "slack" && self.slack_app_id.is_some(),
            "Verified Slack gateway app required"
        );
        slack::run_with_token(self, bridge, shutdown, &app_token).await
    }

    pub async fn run_identified_telegram_controlled(
        self,
        bridge: Arc<Bridge>,
        shutdown: watch::Receiver<bool>,
        control: TelegramControlReceiver,
    ) -> Result<()> {
        crate::connectors::telegram::run_controlled(self, bridge, shutdown, control).await
    }

    pub async fn run_identified(
        self,
        bridge: Arc<Bridge>,
        mut shutdown: watch::Receiver<bool>,
    ) -> Result<()> {
        if self.kind == "slack" {
            return slack::run(self, bridge, shutdown).await;
        }
        let capacity = Arc::new(Semaphore::new(64));
        let mut tasks = tokio::task::JoinSet::new();
        if self.kind == "telegram" {
            let health_bridge = bridge.clone();
            let result = crate::connectors::telegram::poll(
                self,
                bridge,
                &mut shutdown,
                &capacity,
                &mut tasks,
            )
            .await;
            tasks.abort_all();
            health_bridge.observe_connector(
                "telegram",
                if result.is_ok() {
                    crate::runtime::ConnectorHealth::Stopped
                } else {
                    crate::runtime::ConnectorHealth::Degraded
                },
            );
            return result;
        }
        {
            let mut failures = 0u32;
            let mut session_id = String::new();
            let mut sequence = Value::Null;
            let mut interactions = if self.kind == "discord" {
                super::discord_help::NativeInteractions::new(&bridge.config["discord"])?
            } else {
                None
            };
            loop {
                if *shutdown.borrow() {
                    break;
                }
                let mut discord_phase = DiscordGatewayPhase::Discovery;
                let result = self
                    .socket_once(
                        bridge.clone(),
                        &mut shutdown,
                        &capacity,
                        &mut tasks,
                        &mut session_id,
                        &mut sequence,
                        &mut discord_phase,
                        interactions.as_mut(),
                    )
                    .await;
                if *shutdown.borrow() {
                    break;
                }
                bridge.observe_connector(&self.kind, crate::runtime::ConnectorHealth::Reconnecting);
                if self.kind == "discord"
                    && let Err(error) = &result
                {
                    // Lower layers can contain remote response data. Only
                    // display known, locally generated failure reasons.
                    let phase = discord_phase.label();
                    if let Some(failure) = error.downcast_ref::<SocketConnectFailure>() {
                        eprintln!("Discord Gateway: stage={phase}; {failure}; retrying");
                    } else if let Some(failure) = error.downcast_ref::<DiscordHeartbeatAckTimeout>()
                    {
                        eprintln!("Discord Gateway: stage={phase}; {failure}; retrying");
                    } else {
                        eprintln!(
                            "Discord Gateway: stage={phase}; session attempt failed; retrying"
                        );
                    }
                }
                failures = if result.is_ok() {
                    0
                } else {
                    (failures + 1).min(6)
                };
                tokio::select! {_=shutdown.changed()=>break,_=tokio::time::sleep(Duration::from_secs(1u64<<failures))=>{}}
            }
        }
        tasks.abort_all();
        bridge.observe_connector(&self.kind, crate::runtime::ConnectorHealth::Stopped);
        Ok(())
    }
    async fn socket_once(
        &self,
        bridge: Arc<Bridge>,
        shutdown: &mut watch::Receiver<bool>,
        capacity: &Arc<Semaphore>,
        tasks: &mut tokio::task::JoinSet<()>,
        session_id: &mut String,
        sequence: &mut Value,
        discord_phase: &mut DiscordGatewayPhase,
        mut interactions: Option<&mut super::discord_help::NativeInteractions>,
    ) -> Result<()> {
        let address = match self.kind.as_str() {
            "mattermost" => {
                let mut url = url::Url::parse(&self.base)?;
                url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
                    .map_err(|_| anyhow::anyhow!("Invalid WebSocket URL"))?;
                url.set_path(&format!(
                    "{}/api/v4/websocket",
                    url.path().trim_end_matches('/')
                ));
                url.to_string()
            }

            "discord" => {
                let result = self.api("GET", "gateway/bot", json!({})).await?;
                let address = discord_gateway_address(
                    result["url"]
                        .as_str()
                        .context("Discord Gateway URL missing")?,
                )?;
                *discord_phase = DiscordGatewayPhase::Upgrade;
                address
            }
            _ => bail!("Unknown socket connector"),
        };
        let mut socket = connect_socket(address, None).await?;
        if self.kind == "discord" {
            *discord_phase = DiscordGatewayPhase::Hello;
            eprintln!("Discord Gateway: WebSocket upgraded (HTTP 101); waiting for HELLO");
        }
        if self.kind == "mattermost" {
            socket.send(json!({"seq":1,"action":"authentication_challenge","data":{"token":self.token}}).to_string().into()).await?;
        }
        let mut heartbeat = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(30),
            Duration::from_secs(30),
        );
        let mut awaiting_ack = false;
        let mut hello_received = self.kind != "discord";
        let mut mattermost_authenticated = false;
        let mut native_ready = false;
        let (typing_tx, mut typing_rx) = mpsc::channel::<MattermostTyping>(64);
        let mut typing_seq = 2u64; // 1 is reserved for authentication.
        loop {
            tokio::select! {
                _=shutdown.changed()=>{let _=socket.close(None).await;return Ok(());},
                Some(typing)=typing_rx.recv(), if self.kind == "mattermost" => {
                    if let Some(frame) = typing.frame(typing_seq) {
                        typing_seq += 1;
                        tokio::time::timeout(Duration::from_secs(2), socket.send(frame.to_string().into())).await??;
                    }
                },
                _=heartbeat.tick(),if hello_received=>{
                    if self.kind=="discord" {
                        if awaiting_ack {return Err(DiscordHeartbeatAckTimeout.into());}
                        socket.send(json!({"op":1,"d":sequence}).to_string().into()).await?;awaiting_ack=true;
                    }else{socket.send(tokio_tungstenite::tungstenite::Message::Ping(vec![].into())).await?;}
                },
                message=socket.next()=>{
                    let Some(message)=message else{
                        if self.kind == "discord" {
                            eprintln!("Discord Gateway: stream ended at stage={}; reconnecting", discord_phase.label());
                        }
                        return Ok(());
                    };
                    let message=message?;
                    if let tokio_tungstenite::tungstenite::Message::Close(frame) = &message {
                        if self.kind == "discord" {
                            let phase = discord_phase.label();
                            if let Some(frame) = frame {
                                let code: u16 = frame.code.into();
                                // Invalid sequence and timed-out session require IDENTIFY.
                                if matches!(code, 4007 | 4009) {
                                    invalidate_discord_session(session_id, sequence, interactions.as_deref_mut());
                                }
                                eprintln!("Discord Gateway: close code={code} at stage={phase}; reconnecting");
                            } else {
                                eprintln!("Discord Gateway: close without code at stage={phase}; reconnecting");
                            }
                        }
                        return Ok(());
                    }
                    if message.is_pong() && mattermost_authenticated {
                        bridge.observe_connector("mattermost", crate::runtime::ConnectorHealth::Connected);
                    }
                    if !message.is_text(){continue;}
                    if message.len()>2*1024*1024{bail!("Platform event too large");}
                    let value:Value=serde_json::from_str(message.to_text()?)?;

                    if self.kind=="discord" {
                        match value["op"].as_u64().unwrap_or(0) {
                            10=>{
                                let interval=Duration::from_millis(value["d"]["heartbeat_interval"].as_u64().unwrap_or(30000).clamp(100,120000));heartbeat=tokio::time::interval_at(tokio::time::Instant::now()+interval,interval); awaiting_ack=false;hello_received=true;
                                let identify = session_id.is_empty();
                                *discord_phase = if identify { DiscordGatewayPhase::Identify } else { DiscordGatewayPhase::Resume };
                                let action = if identify { "IDENTIFY" } else { "RESUME" };
                                eprintln!("Discord Gateway: HELLO received; sending {action}");
                                let payload=if identify{json!({"op":2,"d":{"token":self.token,"intents":37377,"properties":{"os":"linux","browser":"soulsteads-messaging-rust","device":"soulsteads-messaging-rust"}}})}else{json!({"op":6,"d":{"token":self.token,"session_id":session_id,"seq":sequence}})};
                                socket.send(payload.to_string().into()).await?;
                                // Discord replays missed dispatches before RESUMED. Admit them
                                // only after sending RESUME for a previously verified session.
                                native_ready = !identify && interactions.as_deref()
                                    .is_some_and(|help| help.session_verified(session_id));
                            },
                            11=>{
                                awaiting_ack=false;
                                if matches!(*discord_phase, DiscordGatewayPhase::Ready) {
                                    bridge.observe_connector("discord", crate::runtime::ConnectorHealth::Connected);
                                }
                            },
                            1=>{socket.send(json!({"op":1,"d":sequence}).to_string().into()).await?;awaiting_ack=true;},
                            7=>{eprintln!("Discord Gateway: server requested reconnect");return Ok(());},
                            9=>{
                                if value["d"] == true && !session_id.is_empty() && sequence.is_u64() {
                                    eprintln!("Discord Gateway: session may resume; reconnecting");
                                } else {
                                    eprintln!("Discord Gateway: invalid session; reconnecting");
                                    invalidate_discord_session(session_id, sequence, interactions.as_deref_mut());
                                }
                                return Ok(());
                            },
                            _=>{}
                        }
                        if !value["s"].is_null(){*sequence=value["s"].clone();}
                        if value["t"]=="READY" {
                            *session_id = value["d"]["session_id"].as_str()
                                .filter(|id| !id.is_empty()).context("Discord READY missing session ID")?.to_owned();
                            if let Some(help) = interactions.as_deref_mut() {
                                help.invalidate_session();
                                if matches!(discord_phase, DiscordGatewayPhase::Identify) {
                                    help.ready(&value, session_id, &self.bot);
                                }
                                native_ready = help.session_verified(session_id);
                            }
                            *discord_phase = DiscordGatewayPhase::Ready;
                            bridge.observe_connector("discord", crate::runtime::ConnectorHealth::Connected);
                            eprintln!("Discord Gateway: READY; session established");
                        } else if value["t"]=="RESUMED" {
                            *discord_phase = DiscordGatewayPhase::Ready;
                            bridge.observe_connector("discord", crate::runtime::ConnectorHealth::Connected);
                            eprintln!("Discord Gateway: RESUMED; session established");
                        }
                        if value["t"] == "INTERACTION_CREATE" {
                            if native_ready && let Some(help) = interactions.as_deref_mut() {
                                help.dispatch(&value, self, &bridge, tasks);
                            }
                            while tasks.try_join_next().is_some() {}
                            continue;
                        }
                    }
                    if self.kind == "mattermost" && value["seq_reply"] == 1 {
                        if value["status"] == "OK" {
                            mattermost_authenticated = true;
                            bridge.observe_connector("mattermost", crate::runtime::ConnectorHealth::Connected);
                        } else {
                            bridge.observe_connector("mattermost", crate::runtime::ConnectorHealth::Degraded);
                            mattermost_authenticated = false;
                        }
                    }
                    let event = self.prepare(&bridge, &value).await?;
                    if let Some(event)=event{
                        let mattermost = self.kind == "mattermost";
                        let input = if mattermost {
                            super::mattermost_attachment::posted_files(&value)
                                .map_or(SocketInput::Chat, SocketInput::MattermostFiles)
                        } else if discord_attachment_caption(&value) {
                            SocketInput::DiscordCaption
                        } else {
                            SocketInput::Chat
                        };
                        spawn_event(self.clone(),bridge.clone(),event,capacity,tasks,
                            mattermost.then(|| typing_tx.clone()), input)?;
                    }
                    while tasks.try_join_next().is_some(){}
                }
            }
        }
    }
}

pub(super) async fn connect_socket(
    address: String,
    config: Option<tokio_tungstenite::tungstenite::protocol::WebSocketConfig>,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
> {
    // Matrix brings AWS-LC and the HTTP client brings ring. Choose the
    // WebSocket provider locally rather than relying on either connector
    // to initialize a process-wide provider before another connects.
    let roots: rustls::RootCertStore = webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect();
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let (socket, _) = tokio_tungstenite::connect_async_tls_with_config(
        address,
        config,
        false,
        Some(tokio_tungstenite::Connector::Rustls(Arc::new(tls))),
    )
    .await
    .map_err(|error| match error {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            SocketConnectFailure::Http(response.status().as_u16())
        }
        // tokio-rustls wraps handshake errors (including certificate
        // validation) in io::Error; only retain their type, never their text.
        tokio_tungstenite::tungstenite::Error::Io(error)
            if error
                .get_ref()
                .is_some_and(|cause| cause.is::<rustls::Error>()) =>
        {
            SocketConnectFailure::Tls
        }
        tokio_tungstenite::tungstenite::Error::Io(_) => SocketConnectFailure::Transport,
        tokio_tungstenite::tungstenite::Error::Tls(_) => SocketConnectFailure::Tls,
        _ => SocketConnectFailure::Protocol,
    })?;
    Ok(socket)
}

#[cfg(test)]
mod telegram_readiness_adapter_tests {
    use super::*;

    #[tokio::test]
    async fn typed_readiness_statuses_and_constructor_boundaries_are_fail_closed() {
        assert_eq!(
            classify_telegram_readiness(Ok(ConnectorTelegramReadiness::PollingReady)),
            TelegramReadiness::VerifiedForPolling
        );
        assert_eq!(
            classify_telegram_readiness(Ok(ConnectorTelegramReadiness::ActiveWebhook)),
            TelegramReadiness::WebhookConflict
        );
        for error in [
            ConnectorError::Configuration,
            ConnectorError::Payload,
            ConnectorError::Authentication,
            ConnectorError::Transport,
            ConnectorError::ProviderRejected,
            ConnectorError::Rejected(401),
            ConnectorError::RateLimited {
                retry_after_seconds: Some(5),
            },
        ] {
            assert_eq!(
                classify_telegram_readiness(Err(error)),
                TelegramReadiness::CredentialOrConnectionFailed
            );
        }
        // The real upstream constructor makes no request. Exercise the positive
        // boundary and call the actual entrypoint only with rejected inputs.
        assert!(telegram_readiness_client(&format!("1:{}", "a".repeat(128))).is_some());
        for invalid in [
            "0:synthetic".to_owned(),
            "9223372036854775808:synthetic".to_owned(),
            "+123:synthetic".to_owned(),
            format!("123:{}", "a".repeat(129)),
        ] {
            assert!(telegram_readiness_client(&invalid).is_none());
            assert_eq!(
                test_telegram_readiness(&invalid).await,
                TelegramReadiness::CredentialOrConnectionFailed
            );
        }
        assert_eq!(
            test_telegram_readiness("").await,
            TelegramReadiness::MissingCredential
        );
    }
}

#[cfg(test)]
#[path = "http_tls_failure_tests.rs"]
mod tls_failure_tests;

#[cfg(test)]
mod discord_gateway_tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn discord_gateway_url_keeps_path_and_other_parameters_without_duplicates() {
        assert_eq!(
            discord_gateway_address("wss://gateway.discord.gg").unwrap(),
            "wss://gateway.discord.gg/?v=10&encoding=json"
        );
        assert_eq!(
            discord_gateway_address("ws://localhost:9000/socket?keep=1&v=8&encoding=etf").unwrap(),
            "ws://localhost:9000/socket?keep=1&v=10&encoding=json"
        );
        for value in [
            "https://example.invalid",
            "wss://user:fixture@example.invalid",
            "wss://example.invalid/#fixture",
        ] {
            assert!(discord_gateway_address(value).is_err());
        }
    }

    #[tokio::test]
    async fn discord_gateway_sends_a_root_path_and_only_reports_sanitized_upgrade_status() {
        for (normalized, expected_target, status) in [
            (false, "?v=10&encoding=json", 400),
            (true, "/?v=10&encoding=json", 503),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let bare = format!("ws://{}", listener.local_addr().unwrap());
            let address = if normalized {
                discord_gateway_address(&bare).unwrap()
            } else {
                format!("{bare}?v=10&encoding=json")
            };
            let simulator = async {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                assert_eq!(line, format!("GET {expected_target} HTTP/1.1\r\n"));
                loop {
                    line.clear();
                    assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                }
                let private = "fixture-private-upgrade-body";
                let reason = if status == 400 {
                    "Bad Request"
                } else {
                    "Service Unavailable"
                };
                stream.get_mut().write_all(format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{private}", private.len()
                ).as_bytes()).await.unwrap();
            };
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(connect_socket(address, None), simulator)
            })
            .await
            .unwrap();
            let error = result.unwrap_err();
            assert_eq!(
                error.to_string(),
                format!("WebSocket upgrade rejected (HTTP {status})")
            );
            assert!(!format!("{error:?}").contains("fixture-private"));
        }
    }
}

#[cfg(all(test, feature = "platform-sdks"))]
mod tls_tests {
    use super::*;
    use std::collections::BTreeMap;
    use tokio::io::AsyncReadExt;

    #[tokio::test]
    async fn mattermost_websocket_starts_tls_in_a_matrix_enabled_build() {
        let directory = tempfile::tempdir().unwrap();
        let mut config = crate::config::defaults();
        config["sessionStorePath"] = serde_json::json!(directory.path().join("store.json"));
        let bridge = Arc::new(
            Bridge::new(config, BTreeMap::new(), directory.path().join("sessions")).unwrap(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("https://{}", listener.local_addr().unwrap());
        let platform = Platform::new("mattermost", &base, "fixture", "bot", "bot");
        let (_stop, mut shutdown) = watch::channel(false);
        let mut tasks = tokio::task::JoinSet::new();
        let capacity = Arc::new(Semaphore::new(1));
        let mut session_id = String::new();
        let mut sequence = Value::Null;
        let mut discord_phase = DiscordGatewayPhase::Discovery;
        let witness = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut header = [0; 6];
            stream.read_exact(&mut header).await.unwrap();
            assert_eq!(
                header[0], 22,
                "TLS handshake record, not a plain HTTP upgrade"
            );
            assert_eq!(header[5], 1, "TLS ClientHello");
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                platform.socket_once(
                    bridge,
                    &mut shutdown,
                    &capacity,
                    &mut tasks,
                    &mut session_id,
                    &mut sequence,
                    &mut discord_phase,
                    None, // Mattermost does not use Discord interactions.
                ),
                witness
            )
        })
        .await
        .unwrap();
        assert!(result.is_err(), "the fixture never completes the handshake");
    }
}

enum Activity {
    Single(String),
    Group(Option<String>),
    Telegram(crate::connectors::telegram::outbound::ToolActivity),
}

fn mattermost_image_type(mime: &str) -> Option<(&'static str, &'static str)> {
    match mime {
        "image/png" => Some(("image/png", "png")),
        "image/jpeg" => Some(("image/jpeg", "jpg")),
        "image/webp" => Some(("image/webp", "webp")),
        "image/gif" => Some(("image/gif", "gif")),
        _ => None,
    }
}

fn mattermost_image_filename(caption: &str, extension: &str) -> String {
    let name = caption.trim();
    if name.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case(extension)
            || (extension == "jpg" && ext.eq_ignore_ascii_case("jpeg"))
    }) {
        return name.to_owned();
    }
    if name.is_empty() || name.len() + extension.len() + 1 > 256 {
        return format!("image.{extension}");
    }
    format!("{name}.{extension}")
}

pub struct PlatformSink {
    pub platform: Platform,
    pub event: Event,
    telegram_approval_buttons: bool,
    activities: Mutex<std::collections::HashMap<String, Activity>>,
    activity_threaded: bool,
    typing_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    mattermost_typing: Option<mpsc::Sender<MattermostTyping>>,
}
impl PlatformSink {
    pub fn new(platform: Platform, event: Event) -> Self {
        Self {
            platform,
            event,
            telegram_approval_buttons: false,
            activities: Mutex::new(std::collections::HashMap::new()),
            activity_threaded: true,
            typing_task: Mutex::new(None),
            mattermost_typing: None,
        }
    }
    pub fn with_thread_isolation(mut self, enabled: bool) -> Self {
        self.activity_threaded = enabled;
        self
    }
    pub(super) fn with_telegram_approval_buttons(mut self, enabled: bool) -> Self {
        self.telegram_approval_buttons = enabled;
        self
    }
    fn reply_event(&self) -> Event {
        let mut event = self.event.clone();
        if self.platform.kind == "mattermost" && !self.activity_threaded {
            event.thread.clear();
        }
        event
    }
    async fn sync_activity_group(&self, id: &str, presentation: &Value) -> Result<()> {
        if id.is_empty() {
            return Ok(());
        }
        let mut activities = self.activities.lock().await;
        let existing = match activities.get(id) {
            Some(Activity::Group(Some(id))) => Some(id.clone()),
            Some(_) => return Ok(()),
            None => {
                // If acknowledgement is lost, the original POST may still
                // have arrived. Never create another post for this group.
                activities.insert(id.to_owned(), Activity::Group(None));
                None
            }
        };
        let event = self.reply_event();
        let updated = match self.platform.kind.as_str() {
            "telegram" => {
                crate::connectors::telegram::outbound::sync_chat_tool_group(
                    &self.platform,
                    &event,
                    presentation,
                    existing.as_deref(),
                )
                .await?
            }
            "slack" => {
                slack::send_tool_activity(&self.platform, &event, presentation, existing.as_deref())
                    .await?
            }
            "mattermost" | "discord" => {
                let text = super::activity_markdown::render(presentation)
                    .context("Invalid Markdown activity group")?;
                if self.platform.kind == "discord" && text.encode_utf16().count() > 1900 {
                    bail!("Discord activity group exceeds message limit");
                }
                if let Some(existing) = existing {
                    self.platform.edit(&event, &existing, &text).await?;
                    existing
                } else if self.platform.kind == "discord" {
                    let posted = self
                        .platform
                        .api(
                            "POST",
                            &format!("channels/{}/messages", segment(&event.room)),
                            json!({"content":text,"flags":4,
                            "message_reference":{"message_id":event.id,"fail_if_not_exists":false},
                            "allowed_mentions":{"parse":[],"replied_user":false}}),
                        )
                        .await?;
                    scalar(&posted["id"])
                } else {
                    self.platform
                        .send_activity(&event, &text, self.activity_threaded)
                        .await?
                }
            }
            _ => return Ok(()),
        };
        if !updated.is_empty() {
            activities.insert(id.to_owned(), Activity::Group(Some(updated)));
        }
        Ok(())
    }
    async fn stop_typing(&self) {
        if let Some(task) = self.typing_task.lock().await.take() {
            task.abort();
            let _ = task.await;
            if self.platform.kind == "slack" && !self.event.thread.is_empty() {
                let platform = self.platform.clone();
                let event = self.event.clone();
                let _ = tokio::time::timeout(
                    Duration::from_millis(500),
                    slack::set_thread_status(&platform, &event, ""),
                )
                .await;
            }
        }
    }
    async fn start_typing(&self) {
        let mut task = self.typing_task.lock().await;
        if task.is_some() {
            return;
        }
        let platform = self.platform.clone();
        let event = self.reply_event();
        let mattermost_typing = self.mattermost_typing.clone();
        *task = Some(tokio::spawn(async move {
            if let Some(sender) = mattermost_typing {
                let active = Arc::new(());
                let mut tick = tokio::time::interval(Duration::from_secs(4));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    tick.tick().await;
                    let typing = MattermostTyping {
                        room: event.room.clone(),
                        root: event.thread.clone(),
                        active: Arc::downgrade(&active),
                    };
                    if matches!(
                        sender.try_send(typing),
                        Err(mpsc::error::TrySendError::Closed(_))
                    ) {
                        return;
                    }
                }
            }
            if platform.kind == "slack" {
                if !event.thread.is_empty() {
                    let _ = slack::set_thread_status(&platform, &event, "is thinking").await;
                }
                return;
            }
            let client = match reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .build()
            {
                Ok(client) => client,
                Err(_) => return,
            };
            let cadence = if platform.kind == "telegram" {
                Duration::from_secs(4)
            } else {
                Duration::from_secs(8)
            };
            let mut ticks = tokio::time::interval(cadence);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                let (endpoint, body) = match platform.kind.as_str() {
                    "telegram" => (
                        "sendChatAction".to_owned(),
                        json!({"chat_id":event.room,"action":"typing","message_thread_id":event.thread.parse::<i64>().ok()}),
                    ),
                    "discord" => (
                        format!("channels/{}/typing", segment(&event.room)),
                        json!({}),
                    ),
                    _ => return,
                };
                let Ok(url) = platform.url(&endpoint) else {
                    return;
                };
                let request = platform.authorize(client.post(url).json(&body));
                if let Ok(response) = request.send().await
                    && response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
                {
                    // Typing is optional. Skip the rest of this turn on throttle.
                    break;
                }
            }
        }));
    }
}
impl Drop for PlatformSink {
    fn drop(&mut self) {
        if let Some(task) = self.typing_task.get_mut().take() {
            task.abort();
        }
    }
}

#[async_trait]
impl Sink for PlatformSink {
    async fn emit_approval_request(
        &self,
        id: &str,
        text: String,
    ) -> Result<Option<crate::runtime::ApprovalMenuReceipt>> {
        use super::telegram::approval_menu::{self, Delivery};
        if self.telegram_approval_buttons {
            match approval_menu::send(&self.platform, &self.event, id, &text).await? {
                Delivery::Inline(receipt) => return Ok(Some(receipt)),
                Delivery::Typed => return Ok(None),
                Delivery::UseLegacyNotice => {}
            }
        }
        self.emit_approval_notice(text).await?;
        Ok(None)
    }

    async fn send_model_menu(
        &self, text: &str, buttons: &[crate::runtime::ModelMenuButton],
    ) -> Result<Option<crate::runtime::ModelMenuReceipt>> {
        super::telegram::model_menu::send(&self.platform, &self.event, text, buttons).await
    }

    async fn finish_typing(&self) {
        self.stop_typing().await;
    }

    async fn emit_final_answer(&self, text: &str) -> Result<()> {
        if self.platform.kind == "telegram" {
            crate::connectors::telegram::outbound::send_final_answer(
                &self.platform,
                &self.reply_event(),
                text,
            )
            .await
        } else {
            self.emit(json!({"type":"response","text":text})).await
        }
    }

    fn mattermost_receipt_identity(&self, event: &Event) -> Option<String> {
        if self.platform.kind != "mattermost"
            || !self.activity_threaded
            || !crate::mattermost_receipts::valid_id(&self.platform.bot)
            || self.event.id != event.id
            || self.event.room != event.room
            || self.event.thread != event.thread
            || self.event.user != event.user
        {
            return None;
        }
        let url = url::Url::parse(&self.platform.url("posts").ok()?).ok()?;
        if url.query().is_some() || url.fragment().is_some() {
            return None;
        }
        Some(format!("{url}\0{}", self.platform.bot))
    }

    async fn deliver_mattermost_reply(
        &self,
        text: &str,
        before_first_post: &mut (dyn FnMut() -> Result<()> + Send),
    ) -> Result<Vec<String>> {
        self.mattermost_receipt_identity(&self.event)
            .context("Invalid Mattermost final reply destination")?;
        let url = self.platform.url("posts")?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(40))
            .build()?;
        let mut ids = Vec::new();
        for text in split_mattermost_reply(text) {
            let request = self
                .platform
                .authorize(client.post(&url).json(&json!({
                    "channel_id": self.event.room,
                    "root_id": self.event.thread,
                    "message": text,
                })))
                .build()?;
            if ids.is_empty() {
                before_first_post()?;
            }
            let response = client
                .execute(request)
                .await
                .map_err(|_| anyhow::anyhow!("Mattermost reply POST not acknowledged"))?;
            if !response.status().is_success() {
                bail!(
                    "Mattermost reply POST not acknowledged ({})",
                    response.status().as_u16()
                );
            }
            let body = read_json(response).await?;
            if body["channel_id"] != self.event.room
                || body["root_id"] != self.event.thread
                || body["user_id"] != self.platform.bot
                || body["message"] != text
            {
                bail!("Mattermost reply acknowledgement did not match the post");
            }
            let id = body["id"]
                .as_str()
                .filter(|id| crate::mattermost_receipts::valid_id(id))
                .context("Missing Mattermost reply post ID")?;
            if ids.iter().any(|previous| previous == id) {
                bail!("Duplicate Mattermost reply post ID");
            }
            ids.push(id.to_owned());
        }
        Ok(ids)
    }

    fn owned(&self) -> Option<Arc<dyn Sink>> {
        let mut sink = Self::new(self.platform.clone(), self.event.clone())
            .with_thread_isolation(self.activity_threaded)
            .with_telegram_approval_buttons(self.telegram_approval_buttons);
        sink.mattermost_typing = self.mattermost_typing.clone();
        Some(Arc::new(sink))
    }
    async fn upload(&self, name: &str, mime: &str, bytes: Vec<u8>) -> Result<()> {
        self.platform
            .upload_media(&self.reply_event(), name, Some(mime), bytes)
            .await
    }
    async fn emit(&self, value: Value) -> Result<()> {
        match value["type"].as_str().unwrap_or("") {
            kind @ ("response" | "error" | "permission_denied" | "notice")
                if kind != "notice"
                    || matches!(
                        self.platform.kind.as_str(),
                        "mattermost" | "telegram" | "slack"
                    ) =>
            {
                let text = value["text"]
                    .as_str()
                    .or_else(|| value["message"].as_str())
                    .unwrap_or("");
                if !text.is_empty() {
                    if self.platform.kind == "telegram"
                        && value["toolPresentation"]["kind"] == "tool_output"
                    {
                        crate::connectors::telegram::outbound::send_tool_output(
                            &self.platform,
                            &self.reply_event(),
                            &value["toolPresentation"],
                            text,
                        )
                        .await?;
                    } else if self.platform.kind == "slack"
                        && value["toolPresentation"]["kind"] == "tool_output"
                    {
                        let mut presentation = value["toolPresentation"].clone();
                        presentation["output"] = json!(text);
                        slack::send_tool_activity(
                            &self.platform,
                            &self.reply_event(),
                            &presentation,
                            None,
                        )
                        .await?;
                    } else {
                        self.platform.send(&self.reply_event(), text).await?;
                    }
                }
            }
            "activity" | "activity_update" => {
                let key = scalar(&value["activityId"]);
                if value["toolPresentation"]["kind"] == "chat_tool_activity" {
                    return self
                        .sync_activity_group(&key, &value["toolPresentation"])
                        .await;
                }
                let text = format!("> {}", value["message"].as_str().unwrap_or("tool"));
                let presentation = if matches!(
                    value["toolPresentation"]["kind"].as_str(),
                    Some("tool_call" | "tool_page")
                ) {
                    &value["toolPresentation"]
                } else {
                    &value["telegramPresentation"]
                };
                let slack_native = self.platform.kind == "slack"
                    && matches!(
                        value["toolPresentation"]["kind"].as_str(),
                        Some("tool_call" | "tool_page")
                    );
                let native = self.platform.kind == "telegram"
                    && matches!(
                        presentation["kind"].as_str(),
                        Some("tool_call" | "tool_page")
                    );
                let mut activities = self.activities.lock().await;
                if let Some(activity) = activities.get_mut(&key) {
                    match activity {
                        Activity::Telegram(activity) if native => {
                            crate::connectors::telegram::outbound::sync_tool_activity(
                                &self.platform,
                                &self.event,
                                activity,
                                presentation,
                            )
                            .await?;
                        }
                        Activity::Single(id) if slack_native => {
                            if slack::send_tool_activity(
                                &self.platform,
                                &self.event,
                                presentation,
                                Some(id),
                            )
                            .await
                            .is_err()
                            {
                                *id = slack::send_tool_activity(
                                    &self.platform,
                                    &self.event,
                                    presentation,
                                    None,
                                )
                                .await?;
                            }
                        }
                        Activity::Single(id) => {
                            if self.platform.edit(&self.event, id, &text).await.is_err() {
                                let id = self
                                    .platform
                                    .send_activity(&self.event, &text, self.activity_threaded)
                                    .await?;
                                *activity = Activity::Single(id);
                            }
                        }
                        Activity::Telegram(_) | Activity::Group(_) => {
                            // A native activity remains native for its lifetime.
                        }
                    }
                } else if slack_native {
                    let id =
                        slack::send_tool_activity(&self.platform, &self.event, presentation, None)
                            .await?;
                    activities.insert(key, Activity::Single(id));
                } else if native {
                    // Insert the native state before the first transport call: a
                    // later chunk can fail after earlier sends have succeeded.
                    activities.insert(
                        key.clone(),
                        Activity::Telegram(
                            crate::connectors::telegram::outbound::ToolActivity::empty(),
                        ),
                    );
                    let Activity::Telegram(activity) = activities.get_mut(&key).unwrap() else {
                        unreachable!("native activity inserted above")
                    };
                    crate::connectors::telegram::outbound::sync_tool_activity(
                        &self.platform,
                        &self.event,
                        activity,
                        presentation,
                    )
                    .await?;
                } else {
                    let id = self
                        .platform
                        .send_activity(&self.event, &text, self.activity_threaded)
                        .await?;
                    activities.insert(key, Activity::Single(id));
                }
            }
            "thinking" => {
                if matches!(
                    self.platform.kind.as_str(),
                    "telegram" | "discord" | "slack"
                ) || self.mattermost_typing.is_some()
                {
                    self.start_typing().await;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
enum SocketInput {
    Chat,
    DiscordCaption,
    MattermostFiles(Vec<Value>),
}

fn discord_attachment_caption(payload: &Value) -> bool {
    payload["t"] == "MESSAGE_CREATE"
        && match &payload["d"]["attachments"] {
            Value::Null => false,
            Value::Array(files) => !files.is_empty(),
            _ => true,
        }
}

fn spawn_event(
    platform: Platform,
    bridge: Arc<Bridge>,
    event: Event,
    capacity: &Arc<Semaphore>,
    tasks: &mut tokio::task::JoinSet<()>,
    mattermost_typing: Option<mpsc::Sender<MattermostTyping>>,
    input: SocketInput,
) -> Result<()> {
    let permit = capacity
        .clone()
        .try_acquire_owned()
        .context("Platform admission queue full")?;
    tasks.spawn(async move {
        let _permit = permit;
        let mut sink = PlatformSink::new(platform.clone(), event.clone()).with_thread_isolation(
            crate::config::boolean(&bridge.config[&event.platform], "threadIsolation"),
        );
        sink.mattermost_typing = mattermost_typing;
        let _ = match input {
            SocketInput::Chat => bridge.handle(event, &sink).await,
            SocketInput::DiscordCaption => bridge.handle_discord_caption(event, &sink).await,
            SocketInput::MattermostFiles(ids) => {
                let file_origin = event.clone();
                let loader = Box::pin(super::mattermost_attachment::load(&platform, &file_origin, ids));
                bridge.handle_mattermost_files(event, &sink, loader).await
            }
        };

    });
    Ok(())
}
pub fn scalar(value: &Value) -> String {
    value.as_str().map(str::to_owned).unwrap_or_else(|| {
        if value.is_number() {
            value.to_string()
        } else {
            String::new()
        }
    })
}
fn segment(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}
pub fn retry_delay(value: Option<f64>) -> u64 {
    value
        .filter(|value| value.is_finite())
        .map(|value| (value * 1000.0).clamp(0.0, 300000.0) as u64)
        .unwrap_or(5000)
}
pub(super) fn split(text: &str, limit: usize) -> Vec<String> {
    let mut output = vec![];
    let mut current = String::new();
    let mut count = 0;
    for character in text.chars() {
        if count + character.len_utf16() > limit {
            output.push(std::mem::take(&mut current));
            count = 0;
        }
        current.push(character);
        count += character.len_utf16();
    }
    if !current.is_empty() {
        output.push(current);
    }
    output
}

fn split_mattermost_reply(mut text: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    while !text.is_empty() {
        let boundary = grapheme_boundary(text, MATTERMOST_REPLY_LIMIT);
        let (chunk, rest) = text.split_at(boundary);
        chunks.push(chunk.to_owned());
        text = rest;
    }
    chunks
}

/// Find the longest prefix that fits in a post without splitting a grapheme.
/// The caller's limit must be at least two UTF-16 units.
pub(crate) fn grapheme_boundary(text: &str, limit: usize) -> usize {
    let mut units = 0;
    let mut boundary = 0;
    for (offset, grapheme) in text.grapheme_indices(true) {
        let next = units + grapheme.encode_utf16().count();
        if next > limit {
            break;
        }
        units = next;
        boundary = offset + grapheme.len();
    }
    if boundary > 0 || text.is_empty() {
        return boundary;
    }
    // A single cluster can exceed the entire limit. Fall back to a scalar
    // boundary so the sender can make progress without losing any text.
    let mut units = 0;
    text.char_indices()
        .find_map(|(offset, character)| {
            let next = units + character.len_utf16();
            if next > limit {
                Some(offset)
            } else {
                units = next;
                None
            }
        })
        .unwrap_or(text.len())
}

pub(super) async fn read_json(response: reqwest::Response) -> Result<Value> {
    if response.status().as_u16() == 204 {
        return Ok(Value::Null);
    }
    let bytes = read_response_body(response).await?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).context("Platform returned invalid JSON")
}

pub(super) async fn read_response_body(response: reqwest::Response) -> Result<Vec<u8>> {
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| anyhow::anyhow!("Platform response stream failed"))?;
        if bytes.len() + chunk.len() > 2 * 1024 * 1024 {
            bail!("Platform response too large");
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
