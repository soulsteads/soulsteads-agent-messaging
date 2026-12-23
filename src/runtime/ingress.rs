//! Human connector admission before command or prompt dispatch.

use super::human_turn::HumanInput;
use super::{
    Bridge, Event, MatrixAdmissionGuard, MatrixTurn, RequestAdmissionGuard, Sink,
    controls::{matrix_control, matrix_query, matrix_session_change},
    csv, matrix_read,
    sessions::{BackendReplyDelivery, BackendSwitchIssue, StoredBackendMismatch},
    telegram_approval_control,
};
use crate::{
    backend::Client,
    config::{boolean, string, strings},
};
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

impl Bridge {
    pub async fn handle(&self, event: Event, sink: &dyn Sink) -> Result<()> {
        self.handle_inner(event, sink, false, None).await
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
            false,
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
            false,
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
        self.handle_inner(event, sink, false, Some(loader)).await
    }

    pub async fn handle_web(&self, event: Event, sink: &dyn Sink) -> Result<()> {
        if event.platform != "web" {
            bail!("Web ingress requires a Web event");
        }
        self.handle_inner(event, sink, true, None).await
    }

    async fn handle_inner(
        &self,
        mut event: Event,
        sink: &dyn Sink,
        source_web_commands: bool,
        file_loader: Option<futures_util::future::BoxFuture<'_, Result<ChatFileInput>>>,
    ) -> Result<()> {
        let file_input = file_loader.is_some();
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
        let allow_env = self
            .env
            .get(&format!("{}_ALLOWED_USERS", event.platform.to_uppercase()));
        let allowed = allow_env
            .map(|value| csv(value))
            .filter(|list| !list.is_empty())
            .unwrap_or_else(|| strings(config, "allowedUsers"));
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
        let trigger = self
            .env
            .get(&format!("{}_TRIGGER", event.platform.to_uppercase()))
            .map(String::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| string(&self.config, "trigger"));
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
        let mut removed_matrix_id = false;
        let query = if question_control || approval_alias || telegram_approval_control(&event) {
            Some(trimmed.to_owned())
        } else if !trigger.is_empty() && trimmed.starts_with(trigger) {
            Some(trimmed[trigger.len()..].trim().to_owned())
        } else if event.platform == "matrix"
            && !matrix_user_id.is_empty()
            && trimmed.contains(&matrix_user_id)
        {
            removed_matrix_id = true;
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
        // Classify corrections from the normalized caption before replacing it
        // with the attachment placeholder. Other file captions remain queries.
        let steer = (event.platform == "matrix")
            .then(|| query.split_once(char::is_whitespace).unwrap_or((&query, "")))
            .filter(|(command, _)| command.eq_ignore_ascii_case("/steer"))
            .map(|(_, text)| {
                // Recover a literal in-body ID only when ID normalization ran.
                // An explicit trigger's normalized argument stays authoritative.
                let (raw_command, raw_text) = trimmed
                    .split_once(char::is_whitespace)
                    .unwrap_or((trimmed, ""));
                let correction = if removed_matrix_id && raw_command.eq_ignore_ascii_case("/steer") {
                    raw_text
                } else {
                    text
                };
                correction.trim().to_owned()
            });
        // Files are ordinary queries, never slash controls, even when captioned /reset.
        let file_caption = (file_input
            && matches!(event.platform.as_str(), "slack" | "mattermost"))
        .then(|| query.clone());
        event.text = if file_input {
            "Chat attachment".into()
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
            && event
                .text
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
        if event.platform != "matrix" && !self.take_rate(&event, sink).await? {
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
        if let Some(correction) = steer {
            if correction.is_empty() || file_input || !event.images.is_empty() {
                return sink.emit(json!({"type":"notice","text":"Usage: /steer <correction text> (no attachments)."})).await;
            }
            if !boolean(&self.config["matrix"], "threadIsolation") || event.thread.is_empty() {
                return sink.emit(json!({"type":"notice","text":"Steering requires an isolated Matrix thread."})).await;
            }
            // Capture the active owner and the exact dispatched ACP prompt before
            // yielding for cooldown or Matrix receipt I/O. Don't wait for a
            // busy state lock and accidentally bind to a later prompt.
            let target = conversation.try_lock().ok().and_then(|state| {
                let admission = conversation.matrix_admission.lock().unwrap();
                let owner = admission.turn.as_ref()?;
                if owner.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    return None;
                }
                let Some(Client::Acp(client)) = &state.client else {
                    return None;
                };
                if state.backend != "soulsteads" {
                    return None;
                }
                Some((owner.clone(), client.clone(), client.steer_generation()?))
            });
            let Some((owner, client, generation)) = target else {
                return sink.emit(json!({"type":"notice","text":"No active Soulsteads Harness run in this Matrix thread."})).await;
            };
            if !self.take_rate(&event, sink).await? {
                return Ok(());
            }
            if !event.id.is_empty() {
                matrix_read(sink, &event.id).await;
            }
            let still_owned = !owner.cancelled.load(std::sync::atomic::Ordering::SeqCst)
                && conversation.matrix_admission.lock().unwrap().turn.as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &owner));
            let text = if still_owned {
                client.steer(&correction, generation).await
            } else {
                "No active Soulsteads Harness run in this Matrix thread.".to_owned()
            };
            return sink.emit(json!({"type":"notice","text":text})).await;
        }
        let command = event
            .text
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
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
        let source = if file_input {
            HumanInput::Attachment
        } else if source_web_commands {
            HumanInput::WebCommands
        } else {
            HumanInput::Chat
        };
        let result = self
            .process(&event, &context, &conversation, turn, sink, source)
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
                } else if error.is::<StoredBackendMismatch>() {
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
                    format!("Stored backend identity or workspace differs. Restore the original launcher settings and workspace to reopen that session. {fresh}")
                } else {
                    match event.text.split_whitespace().nth(1) {
                        Some("pi") => "Pi could not start or open its session. Check the gateway logs and Pi sign-in. Make Pi available on the service PATH, or set acp.backends.pi.env.PI_PATH to its absolute executable path.".into(),
                        Some("soulsteads") => "Soulsteads could not start or open its session. Check the gateway logs and make sure acp.backends.soulsteads.command and args start an installed Soulsteads ACP launcher.".into(),
                        _ => "Check the gateway logs, backend launch settings, and backend sign-in.".into(),
                    }
                };
                let text = format!("Backend switch failed; previous selection and histories were preserved. {guidance}");
                let kind = if event.platform == "matrix" { "notice" } else { "response" };
                sink.emit(json!({"type":kind,"text":text})).await?;
            } else if event.platform == "matrix" && matrix_control(&command) {
                let text = format!("ACP control failed: {error}");
                sink.emit(json!({"type":"notice","text":text})).await?;
            } else {
                let message = error
                    .downcast_ref::<crate::native_client::PromptFailure>()
                    .map_or(
                        "Sorry, something went wrong processing your request.",
                        |failure| failure.message.as_str(),
                    );
                let message = error
                    .downcast_ref::<crate::acp::PromptRateLimited>()
                    .map_or_else(|| message.to_string(), ToString::to_string);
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
