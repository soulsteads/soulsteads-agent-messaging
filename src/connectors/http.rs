use super::slack;
use crate::runtime::{Bridge, Event, Sink};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::{Mutex, Semaphore, watch};

#[derive(Clone)]
pub struct Platform {
    pub kind: String,
    pub base: String,
    pub token: String,
    pub bot: String,
    pub username: String,
    pub slack_team: String,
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
            if event.text.trim().is_empty()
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
        }
    }
    fn url(&self, endpoint: &str) -> Result<String> {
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
    fn authorize(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.kind == "discord" {
            request.header("Authorization", format!("Bot {}", self.token))
        } else if self.kind == "telegram" {
            request
        } else {
            request.bearer_auth(&self.token)
        }
    }
    pub async fn api(&self, method: &str, endpoint: &str, body: Value) -> Result<Value> {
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
                value["result"].clone()
            } else {
                value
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
        let chunks = split(text, limit);
        for text in chunks {
            let (endpoint, body) = match self.kind.as_str() {
                "mattermost" => (
                    "posts".into(),
                    json!({"channel_id":event.room,"root_id":event.thread,"message":text}),
                ),

                "discord" => (
                    format!("channels/{}/messages", segment(&event.room)),
                    json!({"content":text,"message_reference":{"message_id":event.id},"allowed_mentions":{"parse":[]}}),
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
        bytes: Vec<u8>,
        form: F,
    ) -> Result<Value>
    where
        F: Fn(reqwest::multipart::Part) -> reqwest::multipart::Form,
    {
        for attempt in 0..6 {
            let part = reqwest::multipart::Part::bytes(bytes.clone()).file_name(name.to_owned());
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
        let response = self
            .upload_multipart(&client, &endpoint, name, bytes, |part| match self.kind.as_str() {
                "mattermost" => reqwest::multipart::Form::new()
                    .text("channel_id", event.room.clone())
                    .part("files", part),
                "discord" => reqwest::multipart::Form::new()
                    .text(
                        "payload_json",
                        json!({"allowed_mentions":{"parse":[]},"attachments":[{"id":0,"filename":name}]}).to_string(),
                    )
                    .part("files[0]", part),
                _ => unreachable!("Telegram uploads dispatch before shared HTTP multipart"),
            })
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

    pub async fn identify(mut self) -> Result<Self> {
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
        Ok(self)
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
            let result = crate::connectors::telegram::poll(
                self,
                bridge,
                &mut shutdown,
                &capacity,
                &mut tasks,
            )
            .await;
            tasks.abort_all();
            return result;
        }
        {
            let mut failures = 0u32;
            let mut session_id = String::new();
            let mut sequence = Value::Null;
            loop {
                if *shutdown.borrow() {
                    break;
                }
                let result = self
                    .socket_once(
                        bridge.clone(),
                        &mut shutdown,
                        &capacity,
                        &mut tasks,
                        &mut session_id,
                        &mut sequence,
                    )
                    .await;
                if *shutdown.borrow() {
                    break;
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
                format!(
                    "{}?v=10&encoding=json",
                    result["url"]
                        .as_str()
                        .context("Discord gateway URL missing")?
                )
            }
            _ => bail!("Unknown socket connector"),
        };
        let mut socket = connect_socket(address, None).await?;
        if self.kind == "mattermost" {
            socket.send(json!({"seq":1,"action":"authentication_challenge","data":{"token":self.token}}).to_string().into()).await?;
        }
        let mut heartbeat = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(30),
            Duration::from_secs(30),
        );
        let mut awaiting_ack = false;
        let mut hello_received = self.kind != "discord";
        loop {
            tokio::select! {
                _=shutdown.changed()=>{let _=socket.close(None).await;return Ok(());},
                _=heartbeat.tick(),if hello_received=>{
                    if self.kind=="discord" {
                        if awaiting_ack {bail!("Discord heartbeat not acknowledged");}
                        socket.send(json!({"op":1,"d":sequence}).to_string().into()).await?;awaiting_ack=true;
                    }else{socket.send(tokio_tungstenite::tungstenite::Message::Ping(vec![].into())).await?;}
                },
                message=socket.next()=>{
                    let Some(message)=message else{return Ok(());}; let message=message?;
                    if message.is_close(){return Ok(());}
                    if !message.is_text(){continue;}
                    if message.len()>2*1024*1024{bail!("Platform event too large");}
                    let value:Value=serde_json::from_str(message.to_text()?)?;

                    if self.kind=="discord" {
                        match value["op"].as_u64().unwrap_or(0) {
                            10=>{
                                let interval=Duration::from_millis(value["d"]["heartbeat_interval"].as_u64().unwrap_or(30000).clamp(100,120000));heartbeat=tokio::time::interval_at(tokio::time::Instant::now()+interval,interval); awaiting_ack=false;hello_received=true;
                                let payload=if session_id.is_empty(){json!({"op":2,"d":{"token":self.token,"intents":37377,"properties":{"os":"linux","browser":"soulsteads-messaging-rust","device":"soulsteads-messaging-rust"}}})}else{json!({"op":6,"d":{"token":self.token,"session_id":session_id,"seq":sequence}})};
                                socket.send(payload.to_string().into()).await?;
                            },
                            11=>awaiting_ack=false,
                            1=>{socket.send(json!({"op":1,"d":sequence}).to_string().into()).await?;awaiting_ack=true;},
                            7=>return Ok(()),
                            9=>{session_id.clear();return Ok(());},
                            _=>{}
                        }
                        if !value["s"].is_null(){*sequence=value["s"].clone();}
                        if value["t"]=="READY"{*session_id=scalar(&value["d"]["session_id"]);}
                    }
                    let event = if self.kind == "mattermost" {
                        self.prepare(&bridge, &value).await?
                    } else {
                        self.map(&value)
                    };
                    if let Some(event)=event{spawn_event(self.clone(),bridge.clone(),event,capacity,tasks)?;}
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
    .map_err(|_| anyhow::anyhow!("Platform WebSocket connection failed"))?;
    Ok(socket)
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
                    &mut sequence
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
    Telegram(crate::connectors::telegram::outbound::ToolActivity),
}

fn tool_heading(presentation: &Value) -> String {
    let label = if presentation["kind"] == "tool_output" {
        "Output"
    } else {
        tool_status(presentation)
    };
    // A label is not Markdown and may not create a mention or link.
    let tool: String = presentation["tool"]
        .as_str()
        .unwrap_or("tool")
        .chars()
        .take(100)
        .map(|ch| {
            if ch.is_alphanumeric() || matches!(ch, ' ' | '-') {
                ch
            } else {
                ' '
            }
        })
        .collect();
    format!("{label} · {}", tool.trim())
}

fn tool_status(presentation: &Value) -> &'static str {
    match presentation["status"].as_str() {
        Some("completed") => "Completed",
        Some("failed") => "Failed",
        Some("running") => "Running",
        _ => "Pending",
    }
}

fn tool_literal(text: &str) -> String {
    let mut units = 0;
    let mut lines = 1;
    for (offset, ch) in text.char_indices() {
        units += ch.len_utf16();
        lines += usize::from(ch == '\n');
        if units > 2000 || lines > 150 {
            return format!("{}\n… (truncated)", &text[..offset]);
        }
    }
    text.to_owned()
}

fn tool_page(presentation: &Value) -> (String, Option<String>) {
    let mode = presentation["mode"].as_str().unwrap_or("trace");
    let active = &presentation["active"];
    let arguments = |entry: &Value| {
        entry["arguments"].as_str().map(|text| {
            let mut chars = text.chars();
            let preview: String = chars.by_ref().take(160).collect();
            if chars.next().is_some() {
                format!("{preview}…")
            } else {
                preview
            }
        })
    };
    if mode == "status" {
        let completed = presentation["completed"].as_u64().unwrap_or(0);
        let count = format!(
            "Completed: {completed} {}",
            if completed == 1 { "tool" } else { "tools" }
        );
        if active.is_null() {
            return (count, None);
        }
        let mut literal = format!("Current: {}\n{count}", tool_heading(active));
        if let Some(args) = arguments(active) {
            literal.push('\n');
            literal.push_str(&args);
        }
        return ("Working…".into(), Some(literal));
    }

    let entries = presentation["entries"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let page = presentation["page"].as_u64().unwrap_or(1);
    let pages = presentation["pages"].as_u64().unwrap_or(1);
    let phase = if entries
        .iter()
        .any(|entry| matches!(entry["status"].as_str(), Some("pending" | "running")))
    {
        "working"
    } else if page == pages && active.is_null() {
        "completed"
    } else {
        "continued"
    };
    let label = if mode == "hermes" {
        "Tool activity"
    } else {
        "Tool trace"
    };
    let heading = if pages > 1 {
        format!("{label} (part {page}/{pages}, {phase})")
    } else {
        format!("{label} ({phase})")
    };
    let mut rows: Vec<(String, usize)> = Vec::new();
    for entry in entries {
        let args = arguments(entry);
        let mut row = if mode == "hermes" {
            crate::tools::rich_tool_header(
                entry["tool"].as_str().unwrap_or("tool"),
                tool_status(entry),
            )
        } else {
            tool_heading(entry)
        };
        if mode == "hermes"
            && args.is_none()
            && let Some((previous, count)) = rows.last_mut()
            && *previous == row
        {
            *count += 1;
            continue;
        }
        if let Some(args) = args {
            row.push_str("  ");
            row.push_str(&args);
        }
        rows.push((row, 1));
    }
    let mut lines = String::new();
    let mut units = 0;
    let mut rendered = 0;
    for (mut row, count) in rows {
        if count > 1 {
            row.push_str(&format!(" (×{count})"));
        }
        units += row.encode_utf16().count() + 1;
        if units > 1900 {
            break;
        }
        lines.push_str(&row);
        lines.push('\n');
        rendered += count;
    }
    if rendered < entries.len() {
        lines.push_str(&format!(
            "… {} more tool calls omitted",
            entries.len() - rendered
        ));
    }
    (heading, Some(lines.trim_end_matches('\n').to_owned()))
}

pub struct PlatformSink {
    pub platform: Platform,
    pub event: Event,
    activities: Mutex<std::collections::HashMap<String, Activity>>,
    activity_threaded: bool,
}
impl PlatformSink {
    pub fn new(platform: Platform, event: Event) -> Self {
        Self {
            platform,
            event,
            activities: Mutex::new(std::collections::HashMap::new()),
            activity_threaded: true,
        }
    }
    pub fn with_thread_isolation(mut self, enabled: bool) -> Self {
        self.activity_threaded = enabled;
        self
    }
    fn reply_event(&self) -> Event {
        let mut event = self.event.clone();
        if self.platform.kind == "mattermost" && !self.activity_threaded {
            event.thread.clear();
        }
        event
    }

    async fn structured_tool_notice(
        &self,
        event: &Event,
        id: Option<&str>,
        presentation: &Value,
        text: Option<&str>,
    ) -> Result<String> {
        let (heading, page_literal) = if presentation["kind"] == "tool_page" {
            tool_page(presentation)
        } else {
            (tool_heading(presentation), None)
        };
        let text = page_literal.as_deref().or(text);
        let literal = text.filter(|s| !s.is_empty()).map(tool_literal);
        if self.platform.kind == "slack" {
            return slack::tool_notice(&self.platform, event, id, &heading, literal.as_deref())
                .await;
        }
        let mut body = heading;
        if let Some(literal) = literal
            .as_deref()
            .filter(|_| self.platform.kind == "discord")
        {
            body.push_str("\n```\n");
            let mut units = body.encode_utf16().count();
            let mut ticks = 0;
            for ch in literal.chars() {
                ticks = if ch == '`' { ticks + 1 } else { 0 };
                let separator = ticks == 3;
                units += ch.len_utf16() + usize::from(separator);
                if units > 1950 {
                    body.push_str("\n… (truncated)");
                    break;
                }
                // An embedded fence must not end the literal block.
                if separator {
                    body.push('\u{200b}');
                    ticks = 1;
                }
                body.push(ch);
            }
            body.push_str("\n```");
        } else if let Some(literal) = literal {
            // Markdown also recognizes CR/CRLF as line breaks. Indent those
            // lines too, so every line stays in the literal block.
            let literal = literal.replace("\r\n", "\n").replace('\r', "\n");
            body.push('\n');
            for line in literal.split('\n') {
                body.push_str("\n    ");
                body.push_str(line);
            }
        }
        if let Some(id) = id {
            self.platform.edit(event, id, &body).await?;
            Ok(id.to_owned())
        } else {
            self.platform
                .send_activity(event, &body, self.activity_threaded)
                .await
        }
    }
}
#[async_trait]
impl Sink for PlatformSink {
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
        for text in split(text, 3900) {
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
        Some(Arc::new(
            Self::new(self.platform.clone(), self.event.clone())
                .with_thread_isolation(self.activity_threaded),
        ))
    }
    async fn upload(&self, name: &str, _mime: &str, bytes: Vec<u8>) -> Result<()> {
        self.platform.upload(&self.reply_event(), name, bytes).await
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
                    } else if kind == "response"
                        && crate::tools::chat_tool_presentation(&self.platform.kind)
                        && value["toolPresentation"]["kind"] == "tool_output"
                    {
                        self.structured_tool_notice(
                            &self.reply_event(),
                            None,
                            &value["toolPresentation"],
                            Some(text),
                        )
                        .await?;
                    } else {
                        self.platform.send(&self.reply_event(), text).await?;
                    }
                }
            }
            "activity" | "activity_update" => {
                let key = scalar(&value["activityId"]);
                let text = format!("> {}", value["message"].as_str().unwrap_or("tool"));
                let presentation = if matches!(
                    value["toolPresentation"]["kind"].as_str(),
                    Some("tool_call" | "tool_page")
                ) {
                    &value["toolPresentation"]
                } else {
                    &value["telegramPresentation"]
                };
                let native = self.platform.kind == "telegram"
                    && matches!(
                        presentation["kind"].as_str(),
                        Some("tool_call" | "tool_page")
                    );
                let mut activities = self.activities.lock().await;
                if crate::tools::chat_tool_presentation(&self.platform.kind)
                    && matches!(
                        value["toolPresentation"]["kind"].as_str(),
                        Some("tool_call" | "tool_page")
                    )
                {
                    let prior = match activities.get(&key) {
                        Some(Activity::Single(id)) => Some(id.as_str()),
                        _ => None,
                    };
                    let presentation = &value["toolPresentation"];
                    let arguments = presentation["arguments"].as_str();
                    let id = self
                        .structured_tool_notice(&self.event, prior, presentation, arguments)
                        .await?;
                    activities.insert(key, Activity::Single(id));
                    return Ok(());
                }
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
                        Activity::Single(id) => {
                            if self.platform.edit(&self.event, id, &text).await.is_err() {
                                let id = self
                                    .platform
                                    .send_activity(&self.event, &text, self.activity_threaded)
                                    .await?;
                                *activity = Activity::Single(id);
                            }
                        }
                        Activity::Telegram(_) => {
                            // A native activity remains native for its lifetime.
                        }
                    }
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
            "thinking" => match self.platform.kind.as_str() {
                "telegram" => {
                    crate::connectors::telegram::outbound::typing(&self.platform, &self.event).await
                }
                "discord" => {
                    let _ = self
                        .platform
                        .api(
                            "POST",
                            &format!("channels/{}/typing", segment(&self.event.room)),
                            json!({}),
                        )
                        .await;
                }
                _ => {}
            },
            _ => {}
        }
        Ok(())
    }
}
fn spawn_event(
    platform: Platform,
    bridge: Arc<Bridge>,
    event: Event,
    capacity: &Arc<Semaphore>,
    tasks: &mut tokio::task::JoinSet<()>,
) -> Result<()> {
    let permit = capacity
        .clone()
        .try_acquire_owned()
        .context("Platform admission queue full")?;
    tasks.spawn(async move {
        let _permit = permit;
        let sink = PlatformSink::new(platform, event.clone()).with_thread_isolation(
            crate::config::boolean(&bridge.config[&event.platform], "threadIsolation"),
        );
        let _ = bridge.handle(event, &sink).await;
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
pub(super) async fn read_json(response: reqwest::Response) -> Result<Value> {
    if response.status().as_u16() == 204 {
        return Ok(Value::Null);
    }
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| anyhow::anyhow!("Platform response stream failed"))?;
        if bytes.len() + chunk.len() > 2 * 1024 * 1024 {
            bail!("Platform response too large");
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_slice(&bytes).context("Platform returned invalid JSON")
}
