use crate::{
    config::{boolean, string},
    runtime::{Bridge, Event, Sink},
};
use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;
use whatsapp_rust::bot::{Bot, MessageContext};
use whatsapp_rust_sqlite_storage::SqliteStore;

pub fn write_pairing_qr(directory: &std::path::Path, code: &str) -> Result<()> {
    let image = qrcode::QrCode::new(code.as_bytes())?
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(320, 320)
        .build();
    crate::store::write_private(&directory.join("pairing-qr.svg"), image.as_bytes())
}

pub struct WhatsAppSink {
    context: MessageContext,
    typing: Arc<WhatsAppTyping>,
    activities: Arc<tokio::sync::Mutex<std::collections::HashMap<String, Option<String>>>>,
}
#[derive(Default)]
struct WhatsAppTyping {
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}
impl Drop for WhatsAppTyping {
    fn drop(&mut self) {
        if let Some(task) = self.task.get_mut().take() {
            task.abort();
        }
    }
}
impl WhatsAppSink {
    fn new(context: MessageContext) -> Self {
        Self {
            context,
            typing: Default::default(),
            activities: Default::default(),
        }
    }
    async fn start_typing(&self) {
        let mut task = self.typing.task.lock().await;
        if task.is_some() {
            return;
        }
        let client = self.context.client.clone();
        let chat = self.context.info.source.chat.clone();
        *task = Some(tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(4));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let state = client.chatstate();
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(1),
                    state.send_composing(&chat),
                )
                .await;
            }
        }));
    }
    async fn sync_activity(&self, id: &str, text: String) -> Result<()> {
        use whatsapp_rust::waproto::whatsapp as wa;
        let mut activities = self.activities.lock().await;
        if let Some(message_id) = activities.get(id) {
            if let Some(message_id) = message_id {
                self.context
                    .edit_message(
                        message_id.clone(),
                        wa::Message {
                            conversation: Some(text),
                            ..Default::default()
                        },
                    )
                    .await?;
            }
        } else {
            // Reserve the slot before sending: an ambiguous receipt is not
            // proof that it is safe to post a second copy.
            activities.insert(id.to_owned(), None);
            let posted = self.context.reply(text).await?;
            activities.insert(id.to_owned(), Some(posted.message_id));
        }
        Ok(())
    }
}
#[async_trait]
impl Sink for WhatsAppSink {
    async fn finish_typing(&self) {
        let mut slot = self.typing.task.lock().await;
        if let Some(task) = slot.take() {
            task.abort();
            let _ = task.await;
            let state = self.context.client.chatstate();
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                state.send_paused(&self.context.info.source.chat),
            )
            .await;
        }
    }

    fn owned(&self) -> Option<Arc<dyn Sink>> {
        Some(Arc::new(Self {
            context: self.context.clone(),
            typing: self.typing.clone(),
            activities: self.activities.clone(),
        }))
    }
    async fn upload(&self, name: &str, mime: &str, bytes: Vec<u8>) -> Result<()> {
        use whatsapp_rust::{download::MediaType, upload::UploadOptions};
        let kind = if mime.starts_with("image/") {
            MediaType::Image
        } else {
            MediaType::Document
        };
        let uploaded = self
            .context
            .client
            .upload(bytes, kind, UploadOptions::new())
            .await?;
        self.context
            .send_message(media_message(name, mime, uploaded))
            .await?;
        Ok(())
    }
    async fn emit(&self, event: Value) -> Result<()> {
        if event["type"] == "thinking" {
            self.start_typing().await;
            return Ok(());
        }
        if matches!(event["type"].as_str(), Some("activity" | "activity_update"))
            && let Some(rows) =
                crate::tools::chat_activity::display_rows(&event["toolPresentation"])
        {
            use crate::tools::chat_activity::DisplayRow;
            let text = rows
                .map(|row| match row {
                    DisplayRow::Terminal { status, command } => match command {
                        Some(command) => format!("💻 terminal — {status}\n{command}"),
                        None => format!("💻 terminal — {status}"),
                    },
                    DisplayRow::Notice { text, .. } => text.to_owned(),
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            if let Some(id) = event["activityId"].as_str().filter(|id| !id.is_empty())
                && !text.is_empty()
            {
                self.sync_activity(id, text).await?;
            }
            return Ok(());
        }
        if let Some(text) = reply_text(&event) {
            self.context.reply(text).await?;
        }
        Ok(())
    }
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

#[cfg(test)]
mod tests {
    use super::{event_from_message, reply_text};
    use serde_json::json;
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
