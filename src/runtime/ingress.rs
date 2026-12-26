//! Human connector admission before command or prompt dispatch.
#[path = "mattermost_native.rs"]
mod mattermost_native;


use super::human_turn::{HumanInput, RequestStage};
use super::{
    Bridge, Event, MatrixAdmissionGuard, MatrixTurn, RequestAdmissionGuard, Sink,
    controls::{matrix_control, matrix_query, matrix_session_change, text_command_alias},
    matrix_read,
    sessions::{BackendReplyDelivery, BackendSwitchIssue, CHAT_BACKENDS, StoredBackendMismatch},
    telegram_approval_control,
};
use crate::config::{boolean, string, strings};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) struct ChatFileInput {
    pub(crate) text: String,
    pub(crate) images: Vec<Value>,
}

impl ChatFileInput {
    fn text(text: String) -> Self {
        Self {
            text,
            images: Vec::new(),
        }
    }
}

#[derive(Clone, Copy)]
enum IngressSource {
    Chat,
    DiscordCaption,
    TelegramAttachment,
    WebCommands,
}

impl Bridge {
    pub async fn handle(&self, event: Event, sink: &dyn Sink) -> Result<()> {
        self.handle_inner(event, sink, IngressSource::Chat, None).await
    }

    /// Preserve Discord's text-only caption path without aliasing it to a control.
    pub(crate) async fn handle_discord_caption(&self, event: Event, sink: &dyn Sink) -> Result<()> {
        if event.platform != "discord" {
            bail!("Discord caption ingress requires a Discord event");
        }
        self.handle_inner(event, sink, IngressSource::DiscordCaption, None).await
    }

    /// Telegram has already resolved media into prompt text. Retain its input
    /// provenance even when the attachment has no separate image blocks.
    pub(crate) async fn handle_telegram_attachment(&self, event: Event, sink: &dyn Sink) -> Result<()> {
        if event.platform != "telegram" {
            bail!("Telegram attachment ingress requires a Telegram event");
        }
        self.handle_inner(event, sink, IngressSource::TelegramAttachment, None).await
    }

    /// Resolve file contents only after the normal Matrix admission reservation.
    #[cfg(feature = "platform-sdks")]
    pub(crate) async fn handle_matrix_file(
        &self,
        event: Event,
        sink: &dyn Sink,
        loader: futures_util::future::BoxFuture<'_, Result<String>>,
    ) -> Result<()> {
        if event.platform != "matrix" {
            bail!("Matrix file ingress requires a Matrix event");
        }
        self.handle_inner(
            event,
            sink,
            IngressSource::Chat,
            Some(Box::pin(
                async move { loader.await.map(ChatFileInput::text) },
            )),
        )
        .await
    }

    /// Resolve Slack attachment text only after normal trigger, replay, and rate checks.
    pub(crate) async fn handle_slack_file(
        &self,
        event: Event,
        sink: &dyn Sink,
        loader: futures_util::future::BoxFuture<'_, Result<String>>,
    ) -> Result<()> {
        if event.platform != "slack" {
            bail!("Slack file ingress requires a Slack event");
        }
        self.handle_inner(
            event,
            sink,
            IngressSource::Chat,
            Some(Box::pin(
                async move { loader.await.map(ChatFileInput::text) },
            )),
        )
        .await
    }

    pub(crate) async fn handle_mattermost_files(
        &self,
        event: Event,
        sink: &dyn Sink,
        loader: futures_util::future::BoxFuture<'_, Result<ChatFileInput>>,
    ) -> Result<()> {
        if event.platform != "mattermost" {
            bail!("Mattermost file ingress requires a Mattermost event");
        }
        self.handle_inner(event, sink, IngressSource::Chat, Some(loader)).await
    }

    pub async fn handle_web(&self, event: Event, sink: &dyn Sink) -> Result<()> {
        if event.platform != "web" {
            bail!("Web ingress requires a Web event");
        }
        self.handle_inner(event, sink, IngressSource::WebCommands, None).await
    }

    async fn handle_inner(
        &self,
        mut event: Event,
        sink: &dyn Sink,
        source: IngressSource,
        file_loader: Option<futures_util::future::BoxFuture<'_, Result<ChatFileInput>>>,
    ) -> Result<()> {
        let file_input = file_loader.is_some();
        let input = match source {
            IngressSource::DiscordCaption => HumanInput::Attachment,
            IngressSource::TelegramAttachment => HumanInput::TelegramAttachment,
            _ if file_input => HumanInput::Attachment,
            IngressSource::WebCommands => HumanInput::WebCommands,
            IngressSource::Chat => HumanInput::Chat,
        };
        if ![
            "matrix",
            "mattermost",
            "discord",
            "slack",
            "telegram",
            "whatsapp",
            "web",
            "cli",
        ]
        .contains(&event.platform.as_str())
        {
            bail!("Unknown connector");
        }
        if !self.conversation_allowed(&event)
            || event.bot
            || event.user.len() > 256
            || event.room.len() > 1024
            || event.thread.len() > 1024
        {
            return Ok(());
        }
        if event.text.encode_utf16().count() > 100_000 {
            return sink
                .emit(json!({"type":"error","message":"Message text is too long."}))
                .await;
        }
        let config = &self.config[&event.platform];
        let allowed = self.allowed_users(&event.platform);
        if !allowed.is_empty() && !allowed.contains(&event.user) {
            return Ok(());
        }
        if strings(config, "ignoreUsers").contains(&event.user)
            || ["ignoreRooms", "ignoreChannels", "ignoreChats"]
                .iter()
                .any(|key| strings(config, key).contains(&event.room))
        {
            return Ok(());
        }
        if event.platform == "matrix" {
            let rooms = strings(config, "allowedRooms");
            if (boolean(config, "strictAllowedRooms") || !rooms.is_empty())
                && !rooms.contains(&event.room)
            {
                return Ok(());
            }
        }
        let context = self.context(&event);
        let trigger = self.trigger(&event.platform);
        let trimmed = event.text.trim();
        let matrix_user_id = sink
            .matrix_user_id()
            .unwrap_or_else(|| string(config, "userId").to_owned());
        // Question controls preserve JSON literally and still require scoped broker admission.
        let question_control = !file_input
            && event.platform == "matrix"
            && trimmed.split_whitespace().next().is_some_and(|word| {
                matches!(word.to_ascii_lowercase().as_str(), "/answer" | "/dismiss")
            });
        // Element reserves slash commands. An exact ordinary-text decision
        // can reach the scoped broker even without addressing the bot.
        let approval_alias = !file_input
            && event.platform == "matrix"
            && boolean(config, "interactivePermissions")
            && trimmed.split_whitespace().next().is_some_and(|word| {
                word.eq_ignore_ascii_case("!approve") || word.eq_ignore_ascii_case("!deny")
            })
            && approval_uuid(trimmed).is_some();
        let query = if question_control || approval_alias || telegram_approval_control(&event) {
            Some(trimmed.to_owned())
        } else if !trigger.is_empty() && trimmed.starts_with(trigger) {
            Some(trimmed[trigger.len()..].trim().to_owned())
        } else if event.platform == "matrix"
            && !matrix_user_id.is_empty()
            && trimmed.contains(&matrix_user_id)
        {
            Some(trimmed.replacen(&matrix_user_id, "", 1).trim().to_owned())
        } else if event.platform == "matrix"
            && let Some(query) = crate::core::name_query(trimmed, string(&self.config, "botName"))
        {
            Some(query)
        } else if event.mentioned
            || (event.direct && event.platform != "discord")
            || event.platform == "web"
            || event.platform == "cli"
            || (matches!(event.platform.as_str(), "matrix" | "mattermost" | "slack")
                && boolean(config, "respondToAllMessages"))
            || (!event.thread.is_empty()
                && (!matches!(event.platform.as_str(), "matrix" | "slack")
                    || boolean(config, "threadIsolation"))
                && (event.platform != "slack" || event.reply_to.is_some())
                && (event.platform != "matrix"
                    || (!trimmed.is_empty()
                        && !trimmed.to_lowercase().starts_with(&trigger.to_lowercase())
                        && !trimmed.contains(&matrix_user_id)))
                && self.has_persisted(&event.platform, &context)?
                && (boolean(config, "respondToThreadReplies")
                    || (event.platform != "matrix"
                        && boolean(config, "respondToImplicitTopicReplies"))))
        {
            Some(trimmed.to_owned())
        } else {
            None
        };
        let Some(query) = query else {
            return Ok(());
        };
        let query = if event.platform == "matrix" {
            query
                .trim_start_matches(|character: char| character == ':' || character.is_whitespace())
                .trim()
                .to_owned()
        } else {
            query
        };
        if query.is_empty() && event.images.is_empty() && !file_input {
            return Ok(());
        }
        // Files are ordinary queries, never slash controls, even when captioned /reset.
        let file_caption = (file_input
            && matches!(event.platform.as_str(), "slack" | "mattermost"))
        .then(|| query.clone());
        event.text = if file_input {
            "Chat attachment".into()
        } else if matches!(input, HumanInput::Chat)
            && event.images.is_empty()
            && let Some(command) = text_command_alias(&event.platform, &query)
        {
            command
        } else {
            query
        };
        if event.platform == "matrix"
            && self
                .restart_pending
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            return sink.emit(json!({"type":"notice","text":"A restart is being dispatched. Please continue after the service returns."})).await;
        }
        if !event.id.is_empty() {
            let mut dedup = self.dedup.lock().await;
            dedup.retain(|_, time| time.elapsed() < Duration::from_secs(600));
            let key = format!("{}\0{}", event.platform, event.id);
            if dedup.contains_key(&key) {
                return Ok(());
            }
            if dedup.len() >= 8192 {
                bail!("Event capacity reached");
            }
            dedup.insert(key, Instant::now());
        }
        if event.platform == "matrix"
            && input
                .command_text(&event.text)
                .split_whitespace()
                .next()
                .is_some_and(|command| command.eq_ignore_ascii_case("/restart"))
        {
            return self.restart_matrix(&event, &context, sink).await;
        }
        let _matrix_work = if event.platform == "matrix" {
            let work = self.matrix_work.clone().read_owned().await;
            if self
                .restart_pending
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return sink.emit(json!({"type":"notice","text":"A restart is being dispatched. Please continue after the service returns."})).await;
            }
            Some(work)
        } else {
            None
        };
        if let Some(slot) = self
            .handoff_cancel_slot(&event, input.command_text(&event.text))
            .await
            && let Some(text) = slot.handoff_control.cancel()
        {
            return sink.emit(json!({"type":"response", "text":text})).await;
        }
        let command = input
            .command_text(&event.text)
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let out_of_band = matches!(command.as_str(), "/cancel" | "/status")
            || (event.platform == "mattermost" && command == "/recover");
        let explicit_handoff = command == "/backend"
            && matches!(input.command_text(&event.text).split_whitespace().skip(1).collect::<Vec<_>>().as_slice(), [_, "--carry"]);
        let non_matrix_gate = event.platform != "matrix"
            && self.handoff_enabled(&event)
            && !out_of_band
            && !(event.platform == "telegram" && matches!(command.as_str(), "/approve" | "/deny"));
        if event.platform != "matrix" && !non_matrix_gate && !self.take_rate(&event, sink).await? {
            return Ok(());
        }
        let conversation = self.conversation(&event.platform, &context).await?;
        let _request_guard = {
            conversation.matrix_admission.lock().unwrap().requests += 1;
            RequestAdmissionGuard(&conversation)
        };
        if conversation.matrix_admission.lock().unwrap().direct_owner {
            return sink
                .emit(json!({"type":"notice","text":"An agent request is already running. Please wait."}))
                .await;
        }
        // Admit ordinary work concurrently, but fence actual handoffs before
        // charging cooldown or loading media. A pending acknowledgement refuses work visibly;
        // that refusal must not consume the next retry's rate budget.
        let _non_matrix_handoff_gate = if non_matrix_gate {
            let Some(guard) = conversation.try_handoff_work(explicit_handoff) else {
                return sink.emit(json!({"type":"response","text":"A request is already running in this conversation. Your message did not run; please retry."})).await;
            };
            if !self.take_rate(&event, sink).await? {
                return Ok(());
            }
            Some(guard)
        } else {
            None
        };
        let (mut turn, mut _admission_guard, refusal) = if event.platform == "matrix" {
            let mut admission = conversation.matrix_admission.lock().unwrap();
            if (matrix_control(&command) || matrix_session_change(&command))
                && (admission.turn.is_some() || admission.control_pending)
            {
                (
                    None,
                    None,
                    Some(
                        "A request is already running. Please wait before using ACP session controls.",
                    ),
                )
            } else if matrix_query(&command) && admission.control_pending {
                (
                    None,
                    None,
                    Some(
                        "Session controls are being updated. Please wait for that change to finish.",
                    ),
                )
            } else if matrix_control(&command) {
                admission.control_pending = true;
                (None, Some(MatrixAdmissionGuard(&conversation, None)), None)
            } else if matrix_query(&command) && admission.turn.is_none() {
                let turn = Arc::new(MatrixTurn::default());
                admission.turn = Some(turn.clone());
                (
                    Some(turn.clone()),
                    Some(MatrixAdmissionGuard(&conversation, Some(turn))),
                    None,
                )
            } else {
                (admission.turn.clone(), None, None)
            }
        } else {
            (None, None, None)
        };
        if let Some(text) = refusal {
            return sink.emit(json!({"type":"notice","text":text})).await;
        }
        let slash_approval = matches!(command.as_str(), "/approve" | "/deny");
        let matrix_approval = event.platform == "matrix" && (approval_alias || slash_approval);
        // Only a decision accepted for the exact scope bypasses prompt cooldown.
        let matrix_approval_recorded = matrix_approval
            && approval_uuid(&event.text).is_some_and(|id| {
                self.permissions.decide(
                    &self.permission_scope(&event, sink, Path::new("")),
                    id,
                    matches!(command.as_str(), "!approve" | "/approve"),
                    &event.id,
                )
            });
        if event.platform == "matrix"
            && !matrix_approval_recorded
            && !self.take_rate(&event, sink).await?
        {
            return Ok(());
        }
        if event.platform == "matrix" && !event.id.is_empty() {
            matrix_read(sink, &event.id).await;
        }
        if let Some(loader) = file_loader {
            let loaded = loader.await.map(|mut files| {
                if let Some(caption) = file_caption {
                    files.text = if event.platform == "slack" {
                        format!(
                            "Slack attachment request\n\nUser caption:\n{caption}{}",
                            files.text
                        )
                    } else if caption.is_empty() && files.text.is_empty() {
                        "The user sent Mattermost image attachments.".to_owned()
                    } else {
                        format!("{caption}{}", files.text)
                    };
                }
                files
            });
            if turn
                .as_ref()
                .is_some_and(|turn| turn.cancelled.load(std::sync::atomic::Ordering::SeqCst))
            {
                return sink
                    .emit(json!({"type":"notice","text":"Request cancelled."}))
                    .await;
            }
            match loaded {
                Ok(files) if files.text.encode_utf16().count() <= 100_000 => {
                    event.text = files.text;
                    event.images.extend(files.images);
                },
                Ok(_) => return sink.emit(json!({"type":"error","message":"Attachment text plus caption exceeds the message limit."})).await,
                Err(error) => return sink.emit(json!({"type":"error","message":format!("Attachment rejected: {error}")})).await,
            };
            if event.platform == "matrix" {
                // An inherited prompt can finish while media is being read. Renew
                // ownership before starting a new turn, or join the current owner.
                let (admitted, own_turn) = {
                    let mut admission = conversation.matrix_admission.lock().unwrap();
                    if admission.control_pending {
                        (None, false)
                    } else if let Some(active) = &admission.turn {
                        (Some(active.clone()), false)
                    } else {
                        let active = Arc::new(MatrixTurn::default());
                        admission.turn = Some(active.clone());
                        (Some(active), true)
                    }
                };
                let Some(admitted) = admitted else {
                    return sink.emit(json!({"type":"notice","text":"Session controls are being updated. Please wait for that change to finish."})).await;
                };
                if own_turn {
                    _admission_guard =
                        Some(MatrixAdmissionGuard(&conversation, Some(admitted.clone())));
                } else if !turn
                    .as_ref()
                    .is_some_and(|previous| Arc::ptr_eq(previous, &admitted))
                {
                    _admission_guard = None;
                }
                turn = Some(admitted);
            }
        }
        if !file_input
            && event.platform == "matrix"
            && self
                .questions
                .decide(
                    &self.permission_scope(&event, sink, Path::new("")),
                    &event.text,
                    sink,
                )
                .await?
        {
            return Ok(());
        }
        let telegram_approval = event.platform == "telegram" && slash_approval;
        if matrix_approval || telegram_approval {
            let decided = matrix_approval_recorded
                || (telegram_approval
                    && approval_argument(&event.text).is_some_and(|id| {
                        self.permissions.decide(
                            &self.permission_scope(&event, sink, Path::new("")),
                            id,
                            command == "/approve",
                            &event.id,
                        )
                    }));
            sink.emit(json!({"type":"notice", "text":if decided { "Approval decision recorded." } else { "No matching pending approval for this request." }})).await?;
            return Ok(());
        }
        // An active prompt can be waiting for a broker decision. Only gate
        // work which made it past the existing approval and question paths.
        // Ordinary Matrix turns retain their collector and follow-up admission
        // through shared guards. A real handoff holds the exclusive guard until
        // target selection and response settlement finish.
        let _handoff_gate = if event.platform == "matrix"
            && self.handoff_enabled(&event)
            && !out_of_band
        {
            let Some(guard) = conversation.try_handoff_work(explicit_handoff) else {
                return sink.emit(json!({"type":"response","text":"A request is already running in this conversation. Your message did not run; please retry."})).await;
            };
            Some(guard)
        } else {
            None
        };
        let result = self
            .process(&event, &context, &conversation, turn, sink, input)
            .await;
        // Dispatch may end without finish_response (for example on ACP failure).
        sink.finish_typing().await;
        if let Err(error) = &result
            && !error.is::<crate::mattermost_receipts::ReplyDeliveryError>()
        {
            if let Some(delivery) = error.downcast_ref::<BackendReplyDelivery>() {
                let text = match delivery {
                    BackendReplyDelivery::Status =>
                        "Backend status could not be delivered. Use /backend status to check again.",
                    BackendReplyDelivery::Selected =>
                        "Backend selection was saved, but delivery of its confirmation could not be verified. Use /backend status to check.",
                };
                let kind = if event.platform == "matrix" { "notice" } else { "response" };
                sink.emit(json!({"type":kind,"text":text})).await?;
            } else if command == "/backend" {
                let guidance = if let Some(issue) = error.downcast_ref::<BackendSwitchIssue>() {
                    issue.to_string()
                } else if let Some(mismatch) = error.downcast_ref::<StoredBackendMismatch>() {
                    let platform = event.platform.as_str();
                    let fresh = match platform {
                        "matrix" if self.config["matrix"]["threadIsolation"] == true =>
                            "For a fresh session, use a new isolated Matrix thread or a separate allowed Matrix room.",
                        "matrix" => "For a fresh session, use a separate allowed Matrix room.",
                        "slack" | "discord" | "mattermost" | "telegram"
                            if boolean(&self.config[platform], "threadIsolation") =>
                            "For a fresh session, use a new isolated thread/topic or a separate allowed conversation.",
                        "whatsapp" | "slack" | "discord" | "mattermost" | "telegram" =>
                            "For a fresh session, use a separate allowed conversation.",
                        _ => "Contact the Messaging operator to start a separate conversation.",
                    };
                    format!("{} The saved session was not reopened. {fresh}", mismatch.guidance())
                } else if let Some(rpc) = error.downcast_ref::<agent_client_protocol::Error>() {
                    protocol_failure_reason(rpc)
                } else {
                    match event.text.split_whitespace().nth(1) {
                        Some("pi") => "Pi could not start or open its session. Check the gateway logs and Pi sign-in. Make Pi available on the service PATH, or set acp.backends.pi.env.PI_PATH to its absolute executable path.".into(),
                        Some("soulsteads") => "Soulsteads could not start or open its session. Check the gateway logs and make sure acp.backends.soulsteads.command and args start an installed Soulsteads ACP launcher.".into(),
                        _ => "Check the gateway logs, backend launch settings, and backend sign-in.".into(),
                    }
                };
                let requested = event.text.split_whitespace().nth(1)
                    .filter(|name| CHAT_BACKENDS.contains(name))
                    .unwrap_or("unrecognized or missing");
                let selected = self.selected(&event.platform, &context).ok();
                let selected = selected.as_deref()
                    .filter(|name| CHAT_BACKENDS.contains(name))
                    .unwrap_or("unavailable");
                let text = format!("Backend switch failed; previous selection and histories were preserved.\nRequested backend: {requested}\nCurrent backend: {selected}\nReason: {guidance}\nUse /bridge-config (or /bridge_config) for Messaging setup guidance.");
                let kind = if event.platform == "matrix" { "notice" } else { "response" };
                sink.emit(json!({"type":kind,"text":text})).await?;
            } else if event.platform == "matrix" && matrix_control(&command) {
                let text = format!("ACP control failed: {error}");
                sink.emit(json!({"type":"notice","text":text})).await?;
            } else {
                let selected = self.selected(&event.platform, &context).ok();
                let selected = selected.as_deref()
                    .filter(|name| CHAT_BACKENDS.contains(name))
                    .unwrap_or("unavailable");
                let message = request_failure_message(selected, error);
                sink.emit(json!({"type":"error","message":message})).await?;
            }
        }
        sink.emit(json!({"type":"done"})).await?;
        result
    }
}

fn approval_argument(text: &str) -> Option<&str> {
    let mut words = text.split_whitespace();
    words.next()?;
    let id = words.next()?;
    words.next().is_none().then_some(id)
}

fn approval_uuid(text: &str) -> Option<&str> {
    approval_argument(text).filter(|id| id.len() == 36 && uuid::Uuid::parse_str(id).is_ok())
}

/// Only typed reasons and allow-listed backend labels belong in chat. Provider,
/// process and RPC error strings can include credentials, private paths or prompts.
fn request_failure_message(backend: &str, error: &anyhow::Error) -> String {
    let stage = error.downcast_ref::<RequestStage>();
    let reason = if let Some(rate) = error.downcast_ref::<crate::acp::PromptRateLimited>() {
        rate.to_string()
    } else if let Some(mismatch) = error.downcast_ref::<StoredBackendMismatch>() {
        format!("{} The saved session was not reopened.", mismatch.guidance())
    } else if error.is::<crate::adapters::PiSessionMissing>() {
        "The saved Pi session could not be found in its workspace. Ask the operator to check the original workspace and session storage.".into()
    } else if let Some(rpc) = error.downcast_ref::<agent_client_protocol::Error>() {
        if backend == "pi" {
            pi_protocol_failure_reason(rpc)
        } else {
            protocol_failure_reason(rpc)
        }
    } else if matches!(stage, Some(RequestStage::ConnectionClosed)) {
        "The backend connection closed before completion was confirmed. Check the gateway and backend logs; verify any work before retrying.".into()
    } else if matches!(stage, Some(RequestStage::OpenSession)) {
        "The backend session could not be opened. Check the gateway logs, launcher settings, workspace and backend sign-in.".into()
    } else if matches!(stage, Some(RequestStage::PreparePrompt)) {
        "The gateway could not prepare this request. Check the gateway logs for the specific failure.".into()
    } else if matches!(stage, Some(RequestStage::Prompt)) || error.is::<crate::native_client::PromptFailure>() {
        "The backend request did not complete successfully. Check the gateway and backend logs for the cause; verify any work before retrying.".into()
    } else {
        "The gateway could not complete the request. Check its logs for the specific cause; verify any work before retrying.".into()
    };
    let stage = stage.map_or_else(|| "Not determined".to_owned(), ToString::to_string);
    let setup = if backend == "pi" {
        "Use /bridge-config pi (or /bridge_config pi) for Pi setup guidance. For provider sign-in or model changes, ask the operator to check the configuration used by the Messaging service. Do not send credentials in chat."
    } else {
        "Use /bridge-config (or /bridge_config) for Messaging setup guidance."
    };
    format!("Request failed. Backend: {backend}. Stage: {stage}. {reason} {setup}")
}

fn pi_protocol_failure_reason(rpc: &agent_client_protocol::Error) -> String {
    use crate::adapters::PiFailure;
    let code: i32 = rpc.code.into();
    let guidance = match PiFailure::from_code(code) {
        Some(PiFailure::PromptRejected) =>
            "Pi reported that it rejected the prompt at submission (ACP -32071). Check the selected model, provider sign-in, and Pi availability in the Messaging service. Pi did not provide a safe underlying cause. Check any recorded work before retrying.",
        Some(PiFailure::PromptRejectedNoModelReported) =>
            "Pi rejected the prompt (ACP -32075). Its last observed session state reported no selected LLM. Ask the operator to configure or select a model and its provider in Pi under the Messaging service account. This may explain the rejection; its exact cause was not identified. Check any recorded work before retrying.",
        Some(PiFailure::Generation) =>
            "Pi reported that generation failed (ACP -32072). Check the provider sign-in, selected model, availability and quota using the same Pi configuration as the Messaging service. The precise underlying cause was not identified. Check any partial reply or tool activity before retrying.",
        Some(PiFailure::UnexpectedAbort) =>
            "Pi reported an unexpected abort (ACP -32073). Check its service and recent operator interruptions; confirm whether any tools already ran before retrying.",
        Some(PiFailure::NativeEvent) =>
            "Pi reported a native error event (ACP -32074). Ask the operator to check Pi's service and configuration; confirm whether any tools already ran before retrying.",
        _ if code == -32603 =>
            "Pi reported an internal error (ACP -32603) without a more specific failure category. Check the configured model and provider, whether Pi is signed in under the Messaging service account, and the gateway and Pi logs for the cause. Check any partial reply or tool activity before retrying.",
        _ => return protocol_failure_reason(rpc),
    };
    guidance.into()
}

// The protocol defines numeric codes; message and data are provider-controlled.
fn protocol_failure_reason(rpc: &agent_client_protocol::Error) -> String {
    let code: i32 = rpc.code.into();
    match code {
        -32000 => "The backend reported authentication required (ACP -32000). Check the backend's own sign-in or provider configuration.".into(),
        -32002 => "The backend reported a resource was not found (ACP -32002). Check its workspace and configuration.".into(),
        -32700 | -32600 => format!("The backend reported a protocol request error (ACP {code}). Check backend compatibility and version."),
        -32601 => "The backend reported an unsupported operation (ACP -32601). Check backend compatibility and version.".into(),
        -32602 => "The backend rejected the operation parameters (ACP -32602). Check backend compatibility and configuration.".into(),
        -32603 => "The backend reported an internal error (ACP -32603). Check its logs for the underlying cause; verify any work before retrying.".into(),
        -32800 => "The backend reported the request was cancelled (ACP -32800). Verify any work before retrying.".into(),
        _ => format!("The backend reported ACP error {code}. Check the gateway and backend logs for the underlying cause; verify any work before retrying."),
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn reported_harness_codes_are_preserved_without_raw_message_or_data() {
        for (code, expected) in [
            (-32000, "authentication required"),
            (-32603, "internal error"),
            (-32071, "rejected the prompt at submission"),
            (-32072, "generation failed"),
            (-32073, "unexpected abort"),
            (-32074, "native error event"),
            (-32075, "reported no selected LLM"),
            (-32002, "resource was not found"),
            (-32800, "request was cancelled"),
            (-32123, "ACP error -32123"),
        ] {
            let error = anyhow::Error::new(agent_client_protocol::Error::new(code, "fixture-private-provider-error")
                .data(json!({"detail":"fixture-private-provider-data"})))
                .context(RequestStage::Prompt);
            let message = request_failure_message("pi", &error);
            assert!(message.contains(expected) && message.contains(&code.to_string()), "{message}");
            assert!(message.contains("Backend: pi") && message.contains("/bridge-config"), "{message}");
            assert!(message.contains("/bridge-config pi") && message.contains("/bridge_config pi"), "{message}");
            assert!(!message.contains("fixture-private"), "{message}");
            if code == -32603 {
                assert!(message.contains("without a more specific failure category"), "{message}");
                assert!(message.contains("model and provider") && message.contains("Messaging service account"), "{message}");
            }
            if (-32075..=-32071).contains(&code) {
                let other = request_failure_message("codex", &error);
                assert!(other.contains(&format!("ACP error {code}")) && !other.contains("Pi reported"), "{other}");
            }
        }
    }
}
