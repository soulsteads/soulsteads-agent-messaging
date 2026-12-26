use crate::{
    config::{boolean, string},
    runtime::{Bridge, Event, Sink},
    tools::chat_activity::{DisplayRow, display_rows},
};
use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Mutex;
use whatsapp_rust::{
    bot::{Bot, MessageContext},
    wacore::proto_helpers::MessageBuilderExt,
    waproto::whatsapp::Message,
};
use whatsapp_rust_sqlite_storage::SqliteStore;

pub fn write_pairing_qr(directory: &std::path::Path, code: &str) -> Result<()> {
    let image = qrcode::QrCode::new(code.as_bytes())?
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(320, 320)
        .build();
    crate::store::write_private(&directory.join("pairing-qr.svg"), image.as_bytes())
}

type ActivityIds = Arc<Mutex<HashMap<String, Option<String>>>>;

/// The connector owns reply/edit selection. The transport only executes the
/// selected operation and returns the SDK's outbound message ID.
#[async_trait]
trait WhatsAppTransport: Clone + Send + Sync + 'static {
    async fn reply(&self, text: &str) -> Result<String>;
    async fn edit(&self, message_id: &str, text: &str) -> Result<()>;
    async fn upload(&self, name: &str, mime: &str, bytes: Vec<u8>) -> Result<()>;
}

#[async_trait]
impl WhatsAppTransport for MessageContext {
    async fn reply(&self, text: &str) -> Result<String> {
        Ok(MessageContext::reply(self, text).await?.message_id)
    }
    async fn edit(&self, message_id: &str, text: &str) -> Result<()> {
        self.edit_message(message_id.to_owned(), Message::text(text))
            .await?;
        Ok(())
    }
    async fn upload(&self, name: &str, mime: &str, bytes: Vec<u8>) -> Result<()> {
        use whatsapp_rust::{download::MediaType, upload::UploadOptions};
        let kind = if mime.starts_with("image/") {
            MediaType::Image
        } else {
            MediaType::Document
        };
        let uploaded = self
            .client
            .upload(bytes, kind, UploadOptions::new())
            .await?;
        self.send_message(media_message(name, mime, uploaded))
            .await?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct WhatsAppSink<T = MessageContext> {
    context: T,
    activity_ids: ActivityIds,
}

impl<T> WhatsAppSink<T> {
    pub fn new(context: T) -> Self {
        Self {
            context,
            activity_ids: Default::default(),
        }
    }
}
#[async_trait]
impl<T: WhatsAppTransport> Sink for WhatsAppSink<T> {
    fn owned(&self) -> Option<Arc<dyn Sink>> {
        Some(Arc::new(self.clone()))
    }
    async fn upload(&self, name: &str, mime: &str, bytes: Vec<u8>) -> Result<()> {
        self.context.upload(name, mime, bytes).await
    }
    async fn emit(&self, event: Value) -> Result<()> {
        if matches!(event["type"].as_str(), Some("activity" | "activity_update"))
            && event["toolPresentation"]["kind"] == "chat_tool_activity"
        {
            let Some(id) = event["activityId"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 128)
            else {
                return Ok(());
            };
            let Some(text) = render_activity(&event["toolPresentation"]) else {
                return Ok(());
            };
            let mut sent = self.activity_ids.lock().await;
            match sent.get(id) {
                Some(Some(message_id)) => self.context.edit(message_id, &text).await?,
                // An uncertain send or a settlement without an original is not
                // permission to duplicate a page or post into another turn.
                Some(None) => {}
                None if event["type"] == "activity" && sent.len() < 16 => {
                    sent.insert(id.to_owned(), None);
                    let message_id = self.context.reply(&text).await?;
                    sent.insert(id.to_owned(), Some(message_id));
                }
                None => {}
            }
        } else if let Some(text) = reply_text(&event) {
            self.context.reply(text).await?;
        }
        Ok(())
    }
}

fn render_activity(presentation: &Value) -> Option<String> {
    let lines = display_rows(presentation)?
        .map(|row| match row {
            DisplayRow::Terminal { status, command } => {
                let mut text = format!("💻 terminal · {status}");
                if let Some(command) = command {
                    // Escape only a triplet that would close WhatsApp's code
                    // span, and separate edge backticks from the wrapper.
                    let command = command.replace(['\r', '\n'], " ").replace("```", "``ˋ");
                    let open_gap = if command.starts_with('`') { "\n" } else { "" };
                    let close_gap = if command.ends_with('`') { "\n" } else { "" };
                    text.push_str(&format!("\n```{open_gap}{command}{close_gap}```"));
                }
                text
            }
            DisplayRow::Notice { text, .. } => text.replace(['\r', '\n', '\t'], " "),
        })
        .collect::<Vec<_>>();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn reply_text(event: &Value) -> Option<&str> {
    if !matches!(
        event["type"].as_str(),
        Some("response" | "error" | "permission_denied" | "activity")
    ) {
        return None;
    }
    event["text"]
        .as_str()
        .or(event["message"].as_str())
        .filter(|text| !text.is_empty())
}

pub fn media_message(
    name: &str,
    mime: &str,
    uploaded: whatsapp_rust::upload::UploadResponse,
) -> whatsapp_rust::waproto::whatsapp::Message {
    use whatsapp_rust::waproto::whatsapp as wa;
    if mime.starts_with("image/") {
        wa::Message {
            image_message: wa::message::ImageMessage {
                url: Some(uploaded.url),
                mimetype: Some(mime.into()),
                file_sha256: Some(uploaded.file_sha256.to_vec()),
                file_length: Some(uploaded.file_length),
                media_key: Some(uploaded.media_key.to_vec()),
                file_enc_sha256: Some(uploaded.file_enc_sha256.to_vec()),
                direct_path: Some(uploaded.direct_path),
                media_key_timestamp: Some(uploaded.media_key_timestamp),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
    } else {
        wa::Message {
            document_message: wa::message::DocumentMessage {
                url: Some(uploaded.url),
                mimetype: Some(mime.into()),
                file_sha256: Some(uploaded.file_sha256.to_vec()),
                file_length: Some(uploaded.file_length),
                media_key: Some(uploaded.media_key.to_vec()),
                file_enc_sha256: Some(uploaded.file_enc_sha256.to_vec()),
                direct_path: Some(uploaded.direct_path),
                media_key_timestamp: Some(uploaded.media_key_timestamp),
                file_name: Some(name.into()),
                title: Some(name.into()),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
    }
}

/// Normalizes an SDK message and its parsed metadata into the bridge event.
///
/// This deliberately accepts the SDK's message and info types rather than a
/// `MessageContext`: creating a context requires an SDK client, which the
/// normalization itself does not use.
pub(crate) fn event_from_message(
    message: &whatsapp_rust::waproto::whatsapp::Message,
    info: &whatsapp_rust::wacore::types::message::MessageInfo,
    respond_to_others: bool,
) -> Option<Event> {
    let source = &info.source;
    let self_chat = source.is_from_me && !source.is_group && source.chat.user == source.sender.user;
    if source.is_from_me && !self_chat || !source.is_from_me && !respond_to_others {
        return None;
    }
    let text = message.conversation.as_deref().or_else(|| {
        message
            .extended_text_message
            .as_option()
            .and_then(|message| message.text.as_deref())
    })?;

    Some(Event {
        platform: "whatsapp".into(),
        room: source.chat.to_string(),
        thread: String::new(),
        id: info.id.clone(),
        user: source.sender.user.to_string(),
        text: text.into(),
        direct: self_chat,
        mentioned: text.trim().starts_with('/'),
        bot: false,
        images: vec![],
        reply_to: None,
    })
}

pub async fn build(config: &Value, bridge: Arc<Bridge>) -> Result<Bot> {
    build_inner(
        config,
        bridge,
        whatsapp_rust::transport::TokioWebSocketTransportFactory::new(),
        None,
    )
    .await
}
pub async fn build_with_transport<Factory: whatsapp_rust::transport::TransportFactory + 'static>(
    config: &Value,
    bridge: Arc<Bridge>,
    transport: Factory,
) -> Result<Bot> {
    build_inner(config, bridge, transport, None).await
}

/// Build with a fixed WhatsApp Web version for deterministic SDK tests.
#[doc(hidden)]
pub async fn build_with_transport_and_version<
    Factory: whatsapp_rust::transport::TransportFactory + 'static,
>(
    config: &Value,
    bridge: Arc<Bridge>,
    transport: Factory,
    version: (u32, u32, u32),
) -> Result<Bot> {
    build_inner(config, bridge, transport, Some(version)).await
}

async fn build_inner<Factory: whatsapp_rust::transport::TransportFactory + 'static>(
    config: &Value,
    bridge: Arc<Bridge>,
    transport: Factory,
    version_override: Option<(u32, u32, u32)>,
) -> Result<Bot> {
    let directory = std::path::Path::new(string(config, "authFolder"));
    std::fs::create_dir_all(directory)?;
    let database = directory.join("whatsapp.db");
    let pairing_directory = directory.to_path_buf();
    let store = SqliteStore::new(&database.to_string_lossy()).await?;
    let permits = Arc::new(tokio::sync::Semaphore::new(32));
    let respond_to_others = boolean(config, "respondToOthers");
    let mut builder = Bot::builder()
        .with_backend(store)
        .with_transport_factory(transport);
    if let Some(version) = version_override {
        builder = builder.with_version(version);
    }
    let bot = builder
        .on_qr_code(move |code, _timeout| {
            let directory = pairing_directory.clone();
            async move {
                if write_pairing_qr(&directory, &code).is_ok() {
                    eprintln!("WhatsApp pairing QR is available in the configured authFolder.");
                } else {
                    eprintln!("Unable to write WhatsApp pairing QR.");
                }
            }
        })
        .on_message(move |context: MessageContext| {
            let bridge = bridge.clone();
            let permits = permits.clone();
            async move {
                let Ok(_permit) = permits.try_acquire_owned() else {
                    return;
                };
                let Some(event) =
                    event_from_message(&context.message, &context.info, respond_to_others)
                else {
                    return;
                };
                let sink = WhatsAppSink::new(context);
                let _ = bridge.handle(event, &sink).await;
            }
        })
        .build()
        .await?;
    Ok(bot)
}

pub async fn run(bot: Bot, mut shutdown: tokio::sync::watch::Receiver<bool>) -> Result<()> {
    let client = bot.client();
    let running = bot.run();
    tokio::pin!(running);
    tokio::select! {_=shutdown.changed()=>client.disconnect().await,()=&mut running=>{}}
    Ok(())
}

/// Observe the already-running local SDK state; never initiate another login,
/// read credential storage, or expose pairing material.
pub async fn run_observed(
    bot: Bot,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    bridge: Arc<Bridge>,
) -> Result<()> {
    let client = bot.client();
    let running = bot.run();
    tokio::pin!(running);
    let mut ticks = tokio::time::interval(std::time::Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = shutdown.changed() => { client.disconnect().await; break; },
            () = &mut running => break,
            _ = ticks.tick() => {
                let state = if client.is_connected() && client.is_logged_in() {
                    crate::runtime::ConnectorHealth::Connected
                } else {
                    crate::runtime::ConnectorHealth::AwaitingConnection
                };
                bridge.observe_connector("whatsapp", state);
            }
        }
    }
    bridge.observe_connector("whatsapp", crate::runtime::ConnectorHealth::Stopped);
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/support/acp_fixture_path.rs"]
mod acp_fixture_path;

#[cfg(test)]
mod tests {
    use super::{
        WhatsAppSink, WhatsAppTransport, acp_fixture_path, event_from_message, render_activity,
        reply_text,
    };
    use crate::{runtime::Sink, tools::TurnPresenter};
    use anyhow::Result;
    use async_trait::async_trait;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use whatsapp_rust::{
        wacore::types::message::{MessageInfo, MessageSource},
        waproto::whatsapp as wa,
    };

    // NANP reserves 555-0100 through 555-0199 for fictional use.
    const FIXTURE_USER: &str = "12025550101";
    const OTHER_FIXTURE_USER: &str = "12025550102";

    fn info(is_from_me: bool, is_group: bool, chat: &str, sender: &str) -> MessageInfo {
        let chat_domain = if is_group { "g.us" } else { "s.whatsapp.net" };
        MessageInfo {
            source: MessageSource {
                chat: format!("{chat}@{chat_domain}")
                    .parse()
                    .expect("valid SDK chat JID"),
                sender: format!("{sender}@s.whatsapp.net")
                    .parse()
                    .expect("valid SDK sender JID"),
                is_from_me,
                is_group,
                ..Default::default()
            },
            id: "message-id".into(),
            ..Default::default()
        }
    }

    fn conversation(text: &str) -> wa::Message {
        wa::Message {
            conversation: Some(text.into()),
            ..Default::default()
        }
    }

    #[test]
    fn grouped_activity_has_one_line_break_and_preserves_typed_notices() {
        let rows = json!({"kind":"chat_tool_activity","rows":[
            {"kind":"terminal","status":"completed","command":"cargo test --locked",
             "output":"private stdout"},
            {"kind":"terminal","status":"failed","command":"another `command` now"},
            {"kind":"notice","text":"📖 Reading file_name — completed"},
            {"kind":"terminal","status":"running"}
        ]});
        assert_eq!(
            render_activity(&rows).as_deref(),
            Some(concat!(
                "💻 terminal · completed\n```cargo test --locked```\n",
                "💻 terminal · failed\n```another `command` now```\n",
                "📖 Reading file_name — completed\n",
                "💻 terminal · running"
            ))
        );
        assert!(render_activity(&json!({"kind":"tool_output","text":"ignored"})).is_none());
    }

    #[test]
    fn command_fence_collision_isolated_from_ordinary_backticks() {
        let rows = json!({"kind":"chat_tool_activity","rows":[
            {"kind":"terminal","status":"completed","command":"echo `whoami` now"},
            {"kind":"terminal","status":"failed","command":"`date`"},
            {"kind":"terminal","status":"completed","command":"printf '````' x `date`"}
        ]});
        assert_eq!(
            render_activity(&rows).as_deref(),
            Some(concat!(
                "💻 terminal · completed\n```echo `whoami` now```\n",
                "💻 terminal · failed\n```\n`date`\n```\n",
                "💻 terminal · completed\n```printf '``ˋ`' x `date`\n```"
            ))
        );
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Delivery {
        Reply(String),
        Edit { message_id: String, text: String },
    }

    #[derive(Clone, Default)]
    struct RecordingTransport(Arc<Mutex<Vec<Delivery>>>);

    #[async_trait]
    impl WhatsAppTransport for RecordingTransport {
        async fn reply(&self, text: &str) -> Result<String> {
            self.0.lock().unwrap().push(Delivery::Reply(text.into()));
            Ok("whatsapp-receipt-id".into())
        }
        async fn edit(&self, message_id: &str, text: &str) -> Result<()> {
            self.0.lock().unwrap().push(Delivery::Edit {
                message_id: message_id.into(),
                text: text.into(),
            });
            Ok(())
        }
        async fn upload(&self, _: &str, _: &str, _: Vec<u8>) -> Result<()> {
            unreachable!("the activity fixture never uploads media")
        }
    }

    #[tokio::test]
    async fn grouped_activity_updates_and_settlement_edit_the_original_reply() -> Result<()> {
        let transport = RecordingTransport::default();
        let sink = WhatsAppSink::new(transport.clone());
        let updates_sink = sink.owned().expect("owned sink for callbacks");
        let mut presenter = TurnPresenter::new(Value::Null, "whatsapp", Value::Null)
            .with_chat_tool_groups(Some(true));
        let start = |id, command| {
            json!({
                "sessionUpdate":"tool_call", "toolCallId":id, "title":"bash", "kind":"execute",
                "status":"in_progress", "rawInput":{"command":command}
            })
        };
        let changes = [
            start("first", "pwd"),
            start("second", "git status --token=fixture-preview-credential"),
            json!({"sessionUpdate":"tool_call_update", "toolCallId":"first", "status":"completed"}),
        ];
        for (index, change) in changes.iter().enumerate() {
            let mut events = presenter.update(change);
            assert_eq!(events.len(), 1, "{events:?}");
            let event = events.remove(0);
            assert_eq!(event["activityId"], "chat-tools:0");
            assert_eq!(event["type"], "activity");
            if index == 0 {
                // An update lacking its original cannot create another post.
                let mut unmatched = event.clone();
                unmatched["activityId"] = "unmatched".into();
                unmatched["type"] = "activity_update".into();
                updates_sink.emit(unmatched).await?;
                sink.emit(event).await?;
            } else {
                updates_sink.emit(event).await?;
            }
        }
        let mut settled = presenter.finish();
        assert_eq!(settled.len(), 1);
        assert_eq!(settled[0]["type"], "activity_update");
        assert_eq!(settled[0]["activityId"], "chat-tools:0");
        updates_sink.emit(settled.remove(0)).await?;
        assert!(presenter.finish().is_empty());

        let delivered = transport.0.lock().unwrap();
        let edit = |text: &str| Delivery::Edit {
            message_id: "whatsapp-receipt-id".into(),
            text: text.into(),
        };
        assert_eq!(
            delivered.as_slice(),
            [
                Delivery::Reply("💻 terminal · running\n```pwd```".into()),
                edit("💻 terminal · running\n```pwd```\n💻 terminal · running\n```git status --token=[redacted]```"),
                edit("💻 terminal · completed\n```pwd```\n💻 terminal · running\n```git status --token=[redacted]```"),
                edit(
                    "💻 terminal · completed\n```pwd```\n💻 terminal · outcome unavailable\n```git status --token=[redacted]```"
                ),
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn linked_self_chat_can_use_the_text_command_menu() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let config = crate::config::load(&json!({
            "rateLimitSeconds":0,"sessionStorePath":dir.path().join("sessions.json"),
            "acp":{"command":"not-a-real-fixture-backend","args":[]},
            "whatsapp":{"allowedUsers":[FIXTURE_USER],"respondToOthers":false},
        }).to_string(), &Default::default())?;
        let bridge = crate::runtime::Bridge::new(config, Default::default(), dir.path().join("history"))?;
        let transport = RecordingTransport::default();
        let sink = WhatsAppSink::new(transport.clone());
        let message = conversation("!help");
        assert!(event_from_message(&message, &info(false, false, FIXTURE_USER, OTHER_FIXTURE_USER), false).is_none());
        let event = event_from_message(&message, &info(true, false, FIXTURE_USER, FIXTURE_USER), false).unwrap();
        bridge.handle(event, &sink).await?;
        assert!(matches!(transport.0.lock().unwrap().as_slice(), [Delivery::Reply(text)]
            if text.contains("Bridge commands:") && text.contains("!bridge-config") && text.contains("!model")));
        Ok(())
    }

    #[tokio::test]
    async fn linked_whatsapp_context_handoff_stays_in_the_chat() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("target.jsonl");
        let store = dir.path().join("sessions.json");
        let config = crate::config::load(&json!({
            "rateLimitSeconds":0, "sessionStorePath":store,
            "trigger":"!oc",
            "acp":{"command":acp_fixture_path::acp_fixture(),"args":[],"backends":{"codex":{
                "command":acp_fixture_path::acp_fixture(),"args":[],"transport":"acp",
                "env":{"ACP_FIXTURE_RPC_AUDIT":target}
            }}},
            "whatsapp":{"allowedUsers":[FIXTURE_USER],"respondToOthers":true,"backendContextHandoff":true},
        }).to_string(), &Default::default())?;
        let bridge =
            crate::runtime::Bridge::new(config, Default::default(), dir.path().join("history"))?;
        let transport = RecordingTransport::default();
        let sink = WhatsAppSink::new(transport.clone());
        let send = |id: &str, text: &str, mut metadata: MessageInfo| {
            metadata.id = id.into();
            let event = event_from_message(&conversation(text), &metadata, true)
                .expect("SDK text admitted");
            let bridge = &bridge;
            let sink = &sink;
            async move { bridge.handle(event, sink).await }
        };
        let self_chat = || info(true, false, FIXTURE_USER, FIXTURE_USER);
        let other_chat = || info(false, true, "12025550105", FIXTURE_USER);
        send("seed", "Keep copper-tulip", self_chat()).await?;
        let baseline = std::fs::read(&store)?;
        send("carry", "/backend codex --carry", self_chat()).await?;
        assert!(transport.0.lock().unwrap().iter().any(|delivery|
            matches!(delivery, Delivery::Reply(text) if text.contains("Context handoff to codex queued"))));
        assert!(!target.exists());
        assert_eq!(std::fs::read(&store)?, baseline);
        send("unrelated", "!oc Keep unrelated-glacier", other_chat()).await?;
        assert!(
            !target.exists(),
            "a different WhatsApp chat consumed the queue"
        );
        send("next", "Continue from this chat", self_chat()).await?;
        assert_eq!(
            bridge.selected("whatsapp", &format!("{FIXTURE_USER}@s.whatsapp.net"))?,
            "codex"
        );
        let other_room = other_chat().source.chat.to_string();
        assert_eq!(bridge.selected("whatsapp", &other_room)?, "opencode");
        let calls: Vec<Value> = std::fs::read_to_string(target)?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?;
        let prompts: Vec<_> = calls
            .iter()
            .filter(|call| call["method"] == "session/prompt")
            .collect();
        assert_eq!(prompts.len(), 1);
        let text = prompts[0]["params"]["prompt"][0]["text"].as_str().unwrap();
        assert!(
            text.contains("Keep copper-tulip")
                && text.contains("hello world")
                && text.ends_with("Continue from this chat")
        );
        assert!(!text.contains("unrelated-glacier"));
        bridge.shutdown().await
    }

    #[test]
    fn reply_text_maps_supported_outbound_event_types() {
        for kind in ["response", "error", "permission_denied", "activity"] {
            let event = json!({"type": kind, "text": "reply"});

            assert_eq!(reply_text(&event), Some("reply"), "type={kind}");
        }
    }

    #[test]
    fn reply_text_ignores_non_reply_outbound_event_types() {
        for kind in ["chunk", "tool", "reasoning", "done"] {
            let event = json!({"type": kind, "text": "not a reply"});

            assert_eq!(reply_text(&event), None, "type={kind}");
        }
    }

    #[test]
    fn reply_text_uses_message_only_when_text_is_not_a_string() {
        assert_eq!(
            reply_text(&json!({"type": "response", "message": "fallback"})),
            Some("fallback")
        );
        assert_eq!(
            reply_text(&json!({"type": "response", "text": "preferred", "message": "fallback"})),
            Some("preferred")
        );
        assert_eq!(
            reply_text(&json!({"type": "response", "text": "", "message": "fallback"})),
            None,
            "an empty text string remains selected and is filtered rather than falling back"
        );
    }

    #[test]
    fn normalizes_incoming_conversation_text_when_others_are_enabled() {
        let event = event_from_message(
            &conversation("hello"),
            &info(false, false, FIXTURE_USER, FIXTURE_USER),
            true,
        )
        .expect("allowed incoming text maps to an event");

        assert_eq!(event.platform, "whatsapp");
        assert_eq!(event.room, format!("{FIXTURE_USER}@s.whatsapp.net"));
        assert_eq!(event.thread, "");
        assert_eq!(event.id, "message-id");
        assert_eq!(event.user, FIXTURE_USER);
        assert_eq!(event.text, "hello");
        assert!(!event.direct);
        assert!(!event.mentioned);
        assert!(!event.bot);
        assert!(event.images.is_empty());
        assert_eq!(event.reply_to, None);
    }

    #[test]
    fn normalizes_extended_text_when_conversation_is_absent() {
        let message = wa::Message {
            extended_text_message: wa::message::ExtendedTextMessage {
                text: Some("expanded".into()),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };

        let event = event_from_message(
            &message,
            &info(false, false, FIXTURE_USER, FIXTURE_USER),
            true,
        )
        .expect("extended text maps to an event");

        assert_eq!(event.text, "expanded");
    }

    #[test]
    fn marks_slash_command_text_as_mentioned() {
        let event = event_from_message(
            &conversation("  /help"),
            &info(false, false, FIXTURE_USER, FIXTURE_USER),
            true,
        )
        .expect("allowed command maps to an event");

        assert!(event.mentioned);
    }

    #[test]
    fn maps_outgoing_self_chat_as_direct() {
        let event = event_from_message(
            &conversation("note to self"),
            &info(true, false, FIXTURE_USER, FIXTURE_USER),
            false,
        )
        .expect("self chat is accepted regardless of respondToOthers");

        assert!(event.direct);
        assert_eq!(event.text, "note to self");
    }

    #[test]
    fn rejects_incoming_text_when_others_are_disabled() {
        assert!(
            event_from_message(
                &conversation("hello"),
                &info(false, false, FIXTURE_USER, FIXTURE_USER),
                false,
            )
            .is_none()
        );
    }

    #[test]
    fn rejects_outgoing_other_chat() {
        assert!(
            event_from_message(
                &conversation("outbound"),
                &info(true, false, OTHER_FIXTURE_USER, FIXTURE_USER),
                true,
            )
            .is_none()
        );
    }

    #[test]
    fn rejects_outgoing_group_even_when_sender_matches_chat_user() {
        let group = info(true, true, FIXTURE_USER, FIXTURE_USER);
        assert_eq!(group.source.chat.user, group.source.sender.user);
        assert!(event_from_message(&conversation("outbound group"), &group, true).is_none());
    }

    #[test]
    fn rejects_non_text_messages() {
        assert!(
            event_from_message(
                &wa::Message::default(),
                &info(false, false, FIXTURE_USER, FIXTURE_USER),
                true,
            )
            .is_none()
        );
    }

    #[test]
    fn preserves_empty_text_as_an_event() {
        let event = event_from_message(
            &conversation(""),
            &info(false, false, FIXTURE_USER, FIXTURE_USER),
            true,
        )
        .expect("existing mapping accepts empty conversation text");

        assert_eq!(event.text, "");
    }
}
