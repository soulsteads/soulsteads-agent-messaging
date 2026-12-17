//! Human connector admission before command or prompt dispatch.

use super::{
    Bridge, Event, MatrixAdmissionGuard, MatrixTurn, RequestAdmissionGuard, Sink,
    controls::{matrix_control, matrix_query, matrix_session_change},
    csv, matrix_read, telegram_approval_control,
};
use crate::config::{boolean, string, strings};
use anyhow::{Result, bail};
use serde_json::json;
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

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
        self.handle_inner(event, sink, false, Some(loader)).await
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
        file_loader: Option<futures_util::future::BoxFuture<'_, Result<String>>>,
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
        // Matrix clients such as Element reserve slash-prefixed text. Only
        // the exact UUID form of our plain-text alias bypasses addressing;
        // room, sender, thread, and one-use broker checks still apply.
        let approval_alias = !file_input
            && event.platform == "matrix"
            && boolean(config, "interactivePermissions")
            && matrix_approval_alias(trimmed).is_some();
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
        let slack_caption = (file_input && event.platform == "slack").then(|| query.clone());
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
        if event.platform == "matrix" && !self.take_rate(&event, sink).await? {
            return Ok(());
        }
        if event.platform == "matrix" && !event.id.is_empty() {
            matrix_read(sink, &event.id).await;
        }
        if let Some(loader) = file_loader {
            let loaded = loader.await.map(|text| {
                if let Some(caption) = slack_caption {
                    format!("Slack attachment request\n\nUser caption:\n{caption}{text}")
                } else {
                    text
                }
            });
            if turn
                .as_ref()
                .is_some_and(|turn| turn.cancelled.load(std::sync::atomic::Ordering::SeqCst))
            {
                return sink
                    .emit(json!({"type":"notice","text":"Request cancelled."}))
                    .await;
            }
            event.text = match loaded {
                Ok(text) if text.encode_utf16().count() <= 100_000 => text,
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
        if event.platform == "matrix"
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
        let legacy_approval = matches!(event.platform.as_str(), "matrix" | "telegram")
            && matches!(command.as_str(), "/approve" | "/deny");
        if legacy_approval || approval_alias {
            let decision = if approval_alias {
                matrix_approval_alias(&event.text)
            } else {
                let mut words = event.text.split_whitespace();
                words.next();
                words
                    .next()
                    .filter(|_| words.next().is_none())
                    .map(|id| (command == "/approve", id))
            };
            let decided = decision.is_some_and(|(allow, id)| {
                self.permissions.decide(
                    &self.permission_scope(&event, sink, Path::new("")),
                    id,
                    allow,
                    &event.id,
                )
            });
            sink.emit(json!({"type":"notice", "text":if decided { "Approval decision recorded." } else { "No matching pending approval for this request." }})).await?;
            return Ok(());
        }
        let result = self
            .process(
                &event,
                &context,
                &conversation,
                turn,
                sink,
                source_web_commands,
            )
            .await;
        // Dispatch may end without finish_response (for example on ACP failure).
        sink.finish_typing().await;
        if let Err(error) = &result
            && !error.is::<crate::mattermost_receipts::ReplyDeliveryError>()
        {
            if event.platform == "matrix" && matrix_control(&command) {
                let prefix = if command == "/backend" {
                    "Backend switch failed; previous selection and histories were preserved. Check backend configuration/authentication."
                } else {
                    "ACP control failed:"
                };
                sink.emit(json!({"type":"notice","text":format!("{prefix} {error}")}))
                    .await?;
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

fn matrix_approval_alias(text: &str) -> Option<(bool, &str)> {
    let mut words = text.split_whitespace();
    let command = words.next()?;
    let id = words.next()?;
    if words.next().is_some() || id.len() != 36 || uuid::Uuid::parse_str(id).is_err() {
        return None;
    }
    if command.eq_ignore_ascii_case("!approve") {
        Some((true, id))
    } else if command.eq_ignore_ascii_case("!deny") {
        Some((false, id))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::matrix_approval_alias;

    #[test]
    fn matrix_plain_approval_requires_the_exact_command_and_one_nonce() {
        const ID: &str = "80d8897e-6efb-4ade-b899-31ac8b538614";
        assert_eq!(
            matrix_approval_alias(&format!("!approve {ID}")),
            Some((true, ID))
        );
        assert_eq!(
            matrix_approval_alias(&format!("!DENY {ID}")),
            Some((false, ID))
        );
        for text in [
            "!approve",
            "!deny bogus",
            &format!("!approve {ID} extra"),
            &format!("/deny {ID}"),
            &format!("quoted !approve {ID}"),
        ] {
            assert!(matrix_approval_alias(text).is_none());
        }
    }
}
