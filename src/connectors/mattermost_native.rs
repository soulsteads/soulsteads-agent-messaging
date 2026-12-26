//! Opt-in Mattermost callback receiver; independent of browser/Workspace ingress.
use super::http::Platform;
use crate::{
    config::MATTERMOST_NATIVE_CREDENTIALS,
    runtime::{Bridge, Event},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    net::Ipv4Addr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    net::TcpListener,
    sync::{Semaphore, mpsc, oneshot, watch},
};

const SLASH: &str = "/mattermost/native/slash";
const ACTION: &str = "/mattermost/native/action";
const PROXY_HEADER: &str = "x-messaging-mattermost-key";
const AUTH_CONTEXT: &[u8] = b"agent-messaging/mattermost-native/v1";
const MENU_AGE: Duration = Duration::from_secs(120);
const TRIGGER_AGE: Duration = Duration::from_secs(300);
const RESPONSE_WAIT: Duration = Duration::from_secs(4);
const BODY_LIMIT: usize = 16 * 1024;
type Reply = std::result::Result<Json<Value>, StatusCode>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Config {
    listen_port: u16,
    callback_base: String,
    team_id: String,
}

struct Verifier(hmac::Tag);
impl Verifier {
    fn new(value: &str) -> Self {
        Self(hmac::sign(
            &hmac::Key::new(hmac::HMAC_SHA256, value.as_bytes()),
            AUTH_CONTEXT,
        ))
    }
    fn matches(&self, value: &str) -> bool {
        value.len() <= 128
            && hmac::verify(
                &hmac::Key::new(hmac::HMAC_SHA256, value.as_bytes()),
                AUTH_CONTEXT,
                self.0.as_ref(),
            )
            .is_ok()
    }
}

pub struct Settings {
    config: Config,
    action_url: String,
    proxy_key: Verifier,
    help_token: Verifier,
    model_token: Verifier,
}

fn valid_id(id: &str) -> bool {
    id.len() == 26
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn id_list(value: &Value) -> bool {
    value.as_array().is_some_and(|ids| {
        !ids.is_empty() && ids.iter().all(|id| id.as_str().is_some_and(valid_id))
    })
}

impl Settings {
    /// Check without listening, authenticating to Mattermost, or starting an agent.
    pub fn read(config: &Value, env: &BTreeMap<String, String>) -> Result<Option<Self>> {
        let mm = &config["mattermost"];
        let value = &mm["nativeControls"];
        if value.is_null() {
            return Ok(None);
        }
        ensure!(
            mm["enabled"] == true
                && mm["threadIsolation"] == true
                && mm["allowAllUsers"] != true
                && id_list(&mm["allowedChannels"])
                && id_list(&mm["allowedUsers"]),
            "mattermost.nativeControls requires an enabled, thread-isolated connector with explicit user and channel allowlists"
        );
        let config: Config = serde_json::from_value(value.clone()).map_err(|_| {
            anyhow::anyhow!("mattermost.nativeControls expects listenPort, callbackBase and teamId")
        })?;
        ensure!(
            config.listen_port != 0 && valid_id(&config.team_id),
            "Invalid Mattermost native listen port or team ID"
        );
        let mut url = url::Url::parse(&config.callback_base)
            .map_err(|_| anyhow::anyhow!("Invalid Mattermost native callbackBase"))?;
        ensure!(
            url.scheme() == "https"
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && url.path() == "/",
            "Mattermost native callbackBase must be a private HTTPS origin"
        );
        url.set_path(ACTION);
        let secret = |key: &str, min: usize| -> Result<&str> {
            env.get(key)
                .map(String::as_str)
                .filter(|s| {
                    (min..=128).contains(&s.len())
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                })
                .with_context(|| format!("Missing or invalid {key}"))
        };
        let [proxy_key, help_key, model_key] = MATTERMOST_NATIVE_CREDENTIALS;
        let proxy = secret(proxy_key, 32)?;
        let help = secret(help_key, 16)?;
        let model = secret(model_key, 16)?;
        let help_token = Verifier::new(help);
        let model_token = Verifier::new(model);
        ensure!(
            !help_token.matches(model)
                && !help_token.matches(proxy)
                && !model_token.matches(proxy)
                && ![proxy, help, model].contains(&mm["token"].as_str().unwrap_or("")),
            "Mattermost native credentials must be distinct from each other and from the bot token"
        );
        Ok(Some(Self {
            config,
            action_url: url.into(),
            proxy_key: Verifier::new(proxy),
            help_token,
            model_token,
        }))
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Scope {
    user: String,
    channel: String,
    root: String,
}
impl Scope {
    fn parse(user: &str, channel: &str, root: &str) -> Option<Self> {
        (valid_id(user) && valid_id(channel) && (root.is_empty() || valid_id(root))).then(|| Self {
            user: user.into(),
            channel: channel.into(),
            root: root.into(),
        })
    }
    fn event(&self) -> Event {
        let mut event = Event::web(&self.user, "");
        event.platform = "mattermost".into();
        event.room.clone_from(&self.channel);
        event.thread.clone_from(&self.root);
        event.direct = false;
        event
    }
}

pub(crate) struct ModelTarget {
    pub generation: Instant,
    pub backend: String,
    pub session: String,
    pub option: String,
    pub current: String,
}

pub(crate) struct Choice {
    pub label: String,
    pub value: String,
    pub selected: bool,
}
pub(crate) struct ModelOffer {
    pub choices: Vec<Choice>,
    pub current_label: String,
    pub truncated: bool,
}

struct Pending {
    scope: Scope,
    target: ModelTarget,
    choices: Vec<(String, Choice)>,
    expires: Instant,
}

#[derive(Default)]
struct Ledger {
    commands: HashMap<String, Instant>,
    menus: HashMap<String, Pending>,
}

struct Job {
    menu: Pending,
    index: usize,
    start_by: Instant,
    receipt: oneshot::Sender<String>,
}

struct Receiver {
    settings: Settings,
    bridge: Arc<Bridge>,
    bot: String,
    ledger: Mutex<Ledger>,
    intake: Semaphore,
    jobs: mpsc::Sender<Job>,
}

/// Own one loopback-only listener; callers must supervise `serve` alongside the bot.
pub struct Listener {
    listener: TcpListener,
    state: Arc<Receiver>,
    jobs: mpsc::Receiver<Job>,
}

impl Listener {
    pub async fn bind(
        settings: Settings,
        platform: &Platform,
        bridge: Arc<Bridge>,
    ) -> Result<Self> {
        ensure!(
            platform.kind == "mattermost" && valid_id(&platform.bot),
            "Verified Mattermost bot identity required for native controls"
        );
        let listener =
            TcpListener::bind((Ipv4Addr::LOCALHOST, settings.config.listen_port)).await?;
        let (sender, jobs) = mpsc::channel(8);
        let state = Arc::new(Receiver {
            settings,
            bridge,
            bot: platform.bot.clone(),
            ledger: Mutex::default(),
            intake: Semaphore::new(16),
            jobs: sender,
        });
        Ok(Self {
            listener,
            state,
            jobs,
        })
    }

    pub async fn serve(self, mut stop: watch::Receiver<bool>) -> Result<()> {
        let Self {
            listener,
            state,
            mut jobs,
        } = self;
        let bridge = state.bridge.clone();
        let router = Router::new()
            .route(SLASH, post(slash))
            .route(ACTION, post(action))
            .with_state(state);
        let worker_stop = stop.clone();
        let server = axum::serve(listener, router).with_graceful_shutdown(async move {
            let _ = stop.wait_for(|stop| *stop).await;
        });
        // A disconnected HTTP client must not release the conversation fence
        // while a submitted backend mutation is still in progress.
        let worker = async move {
            while let Some(job) = jobs.recv().await {
                let text = if !*worker_stop.borrow()
                    && Instant::now() < job.start_by
                    && Instant::now() < job.menu.expires
                {
                    bridge
                        .mattermost_set_model(
                            &job.menu.scope.event(),
                            &job.menu.target,
                            &job.menu.choices[job.index].1,
                        )
                        .await
                } else {
                    "That model menu expired. Run /messaging_model again.".into()
                };
                let _ = job.receipt.send(text);
            }
        };
        let (server, ()) = tokio::join!(server.into_future(), worker);
        Ok(server?)
    }
}

impl Receiver {
    fn allowed(&self, scope: &Scope) -> bool {
        let mm = &self.bridge.config["mattermost"];
        let contains = |field: &str, id: &str| {
            mm[field]
                .as_array()
                .is_some_and(|list| list.iter().any(|item| item == id))
        };
        scope.user != self.bot
            && contains("allowedUsers", &scope.user)
            && contains("allowedChannels", &scope.channel)
            && self.bridge.user_allowed(&scope.event())
    }
    async fn body(
        &self,
        request: Request,
        mime: &str,
    ) -> std::result::Result<(HeaderMap, axum::body::Bytes), StatusCode> {
        if request.uri().query().is_some() {
            return Err(StatusCode::BAD_REQUEST);
        }
        if !single_header(request.headers(), PROXY_HEADER)
            .is_some_and(|s| self.settings.proxy_key.matches(s))
        {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if !single_header(request.headers(), "content-type")
            .and_then(|s| s.split(';').next())
            .is_some_and(|s| s.trim().eq_ignore_ascii_case(mime))
        {
            return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        let (parts, body) = request.into_parts();
        let bytes = tokio::time::timeout(Duration::from_secs(2), to_bytes(body, BODY_LIMIT))
            .await
            .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        Ok((parts.headers, bytes))
    }
}

fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut matches = headers.get_all(name).iter();
    let header = matches.next()?.to_str().ok()?;
    matches.next().is_none().then_some(header)
}

fn slash_reply(text: &str) -> Json<Value> {
    Json(json!({"response_type":"ephemeral", "skip_slack_parsing":true, "text":text}))
}

pub(crate) fn literal(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if "\\`*_{}[]<>#+.!~|".contains(c) {
            out.push('\\');
        }
        out.push(c);
        if c == '@' {
            out.push('\u{200b}');
        }
    }
    out
}

async fn slash(State(receiver): State<Arc<Receiver>>, request: Request) -> Reply {
    let _permit = receiver
        .intake
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let (headers, bytes) = receiver
        .body(request, "application/x-www-form-urlencoded")
        .await?;
    let mut fields = HashMap::new();
    for (key, value) in url::form_urlencoded::parse(&bytes) {
        if matches!(
            key.as_ref(),
            "team_id"
                | "channel_id"
                | "user_id"
                | "root_id"
                | "token"
                | "command"
                | "trigger_id"
                | "text"
        ) && fields.insert(key, value).is_some()
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    let field = |name: &str| {
        fields
            .get(name)
            .map(|v| v.as_ref())
            .ok_or(StatusCode::BAD_REQUEST)
    };
    let command = field("command")?;
    let token = match command {
        "/messaging_help" => &receiver.settings.help_token,
        "/messaging_model" => &receiver.settings.model_token,
        _ => return Err(StatusCode::FORBIDDEN),
    };
    if !token.matches(field("token")?)
        || !single_header(&headers, "authorization")
            .and_then(|s| s.split_once(' '))
            .is_some_and(|(prefix, value)| {
                prefix.eq_ignore_ascii_case("token") && token.matches(value)
            })
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let scope = Scope::parse(field("user_id")?, field("channel_id")?, field("root_id")?)
        .ok_or(StatusCode::BAD_REQUEST)?;
    if field("team_id")? != receiver.settings.config.team_id || !receiver.allowed(&scope) {
        return Err(StatusCode::FORBIDDEN);
    }
    let trigger = field("trigger_id")?;
    if trigger.is_empty() || trigger.len() > 1024 || !trigger.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let now = Instant::now();
    {
        let mut ledger = receiver.ledger.lock().unwrap();
        ledger.commands.retain(|_, expires| *expires > now);
        if ledger.commands.contains_key(trigger) {
            return Err(StatusCode::CONFLICT);
        }
        if ledger.commands.len() >= 2048 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        ledger.commands.insert(trigger.into(), now + TRIGGER_AGE);
    }
    if !field("text")?.trim().is_empty() {
        return Ok(slash_reply("This command takes no arguments."));
    }
    if command == "/messaging_help" {
        return Ok(slash_reply(
            "**Agent Messaging**\n- `/messaging_help` — Show this private help.\n- `/messaging_model` — Pick a model for the active agent session in this thread.\nAddress the bot in the thread to start or resume a session. These commands do not grant tool approvals.",
        ));
    }
    if scope.root.is_empty() {
        return Ok(slash_reply(
            "Run /messaging_model inside an existing agent thread, not the channel composer.",
        ));
    }
    let event = scope.event();
    let Some((target, offer)) = receiver.bridge.mattermost_model_offer(&event).await else {
        return Ok(slash_reply(
            "No model choices are available for this thread. Open or resume an agent session here and retry when idle.",
        ));
    };
    let mut random = [0_u8; 32];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    use std::fmt::Write as _;
    let mut nonce = String::with_capacity(64);
    for byte in random {
        write!(&mut nonce, "{byte:02x}").unwrap();
    }
    let choices: Vec<_> = offer
        .choices
        .into_iter()
        .enumerate()
        .map(|(i, choice)| (format!("choice{i}"), choice))
        .collect();
    let options: Vec<_> = choices.iter().map(|(key,choice)|json!({"text":if choice.selected {format!("✓ {}",choice.label)} else {choice.label.clone()},"value":key})).collect();
    let more = if offer.truncated {
        "\nThe addressed `/models` command shows more choices."
    } else {
        ""
    };
    let response = json!({"response_type":"ephemeral", "skip_slack_parsing":true,
        "text":format!("Current model: {}{more}",literal(&offer.current_label)),
        "attachments":[{"fallback":"Choose a model with /messaging_model","actions":[{
            "id":"messagingmodel", "type":"select", "name":"Choose a model", "options":options,
            "integration":{"url":receiver.settings.action_url,"context":{"menu":nonce,"root":scope.root}}
        }]}]
    });
    let mut ledger = receiver.ledger.lock().unwrap();
    let now = Instant::now();
    ledger
        .menus
        .retain(|_, menu| menu.expires > now && menu.scope != scope);
    if ledger.menus.len() >= 256 || ledger.menus.contains_key(&nonce) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    ledger.menus.insert(
        nonce,
        Pending {
            scope,
            target,
            choices,
            expires: now + MENU_AGE,
        },
    );
    Ok(Json(response))
}

#[derive(Deserialize)]
struct Action {
    user_id: String,
    channel_id: String,
    team_id: String,
    post_id: String,
    #[serde(rename = "type")]
    kind: String,
    context: ActionContext,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionContext {
    menu: String,
    root: String,
    selected_option: String,
}

async fn action(State(receiver): State<Arc<Receiver>>, request: Request) -> Reply {
    let _permit = receiver
        .intake
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let (_, bytes) = receiver.body(request, "application/json").await?;
    let call: Action = serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
    let scope = Scope::parse(&call.user_id, &call.channel_id, &call.context.root)
        .filter(|s| !s.root.is_empty())
        .ok_or(StatusCode::BAD_REQUEST)?;
    if !valid_id(&call.post_id)
        || call.kind != "select"
        || call.context.menu.len() != 64
        || !call.context.menu.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    if call.team_id != receiver.settings.config.team_id || !receiver.allowed(&scope) {
        return Err(StatusCode::FORBIDDEN);
    }
    let job = receiver
        .jobs
        .try_reserve()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let (menu, index) = {
        let mut ledger = receiver.ledger.lock().unwrap();
        let now = Instant::now();
        ledger.menus.retain(|_, menu| menu.expires > now);
        let menu = ledger
            .menus
            .get(&call.context.menu)
            .ok_or(StatusCode::GONE)?;
        if menu.scope != scope {
            return Err(StatusCode::FORBIDDEN);
        }
        let index = menu
            .choices
            .iter()
            .position(|(key, _)| *key == call.context.selected_option)
            .ok_or(StatusCode::BAD_REQUEST)?;
        // The authenticated Mattermost server recovers `menu` and `root` from
        // the action cookie bound to its ephemeral post ID. The ID is assigned
        // after the slash response; the private context identifies that menu.
        (ledger.menus.remove(&call.context.menu).unwrap(), index)
    };
    let (receipt, result) = oneshot::channel();
    job.send(Job {
        menu,
        index,
        start_by: Instant::now() + RESPONSE_WAIT,
        receipt,
    });
    let text = match tokio::time::timeout(RESPONSE_WAIT, result).await {
        Ok(Ok(text)) => text,
        _ => "Model change not confirmed yet. Run /messaging_model to check before trying again."
            .into(),
    };
    Ok(Json(
        json!({"ephemeral_text":text,"skip_slack_parsing":true}),
    ))
}
