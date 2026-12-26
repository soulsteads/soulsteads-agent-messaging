//! Human commands and legacy turn settlement after connector admission.

use super::{
    Bridge, Conversation, ConversationSlot, Event, MatrixTurn, SessionOpen, Sink,
    controls::{
        effort_config_option, matrix_command_menu, matrix_session_control, model_settings_messages,
        telegram_model_view,
    },
    finish_response, observe_response,
    sessions::{BackendReplyDelivery, BackendSwitchIssue, CHAT_BACKENDS},
};
use crate::{backend::Client, config::boolean};
use anyhow::{Context, Result, bail};
use serde_json::json;
use std::{sync::Arc, time::Instant};

/// Safe, structured context for user-visible request diagnostics. The underlying
/// error remains available to the operator, but its arbitrary text is not sent to chat.
#[derive(Clone, Copy, Debug)]
pub(super) enum RequestStage {
    OpenSession,
    PreparePrompt,
    Prompt,
    ConnectionClosed,
}

impl std::fmt::Display for RequestStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OpenSession => "Opening the backend session",
            Self::PreparePrompt => "Preparing the request",
            Self::Prompt => "Processing the request",
            Self::ConnectionClosed => "Backend connection closed during the request",
        })
    }
}

/// Carries admission provenance independently of the display or prompt text.
#[derive(Clone, Copy)]
pub(super) enum HumanInput {
    Chat,
    WebCommands,
    Attachment,
    TelegramAttachment,
}

impl HumanInput {
    pub(super) fn command_text(self, text: &str) -> &str {
        match self {
            Self::Chat | Self::WebCommands | Self::TelegramAttachment => text,
            Self::Attachment => "",
        }
    }
}

pub(super) struct FinalMedia {
    pub clean: String,
    pub attempted: std::collections::HashSet<String>,
    pub uploaded: usize,
    pub images: usize,
    pub failed: usize,
}

/// Use one bounded, workspace-scoped outbound path for a settled ordinary
/// turn and the first successful target turn of an explicit handoff.
pub(super) async fn deliver_final_media(
    client: &Client,
    sink: &dyn Sink,
    answer: &str,
    tool_results: &str,
    delivery: super::InlineDelivery,
) -> FinalMedia {
    let mut clean = answer.to_owned();
    let mut uploaded = delivery.attempted;
    let mut successful_uploads = delivery.uploaded;
    let mut successful_images = delivery.uploaded;
    let mut failed_uploads = delivery.failed;
    let cwd = client.working_directory();
    for document in [false, true] {
        let (paths, remaining) = crate::core::media(&clean, document);
        clean = remaining;
        let (tool_paths, _) = crate::core::media(tool_results, document);
        for path in tool_paths.into_iter().chain(paths) {
            if uploaded.len() >= 16 {
                break;
            }
            if !uploaded.insert(path.clone()) {
                continue;
            }
            if let Ok(media) = crate::media::read_supported(
                cwd,
                &std::env::temp_dir().join("doclibrary_cache"),
                &path,
                20 * 1024 * 1024,
            ) {
                let is_image = media.mime.starts_with("image/");
                if sink
                    .upload(&media.name, &media.mime, media.bytes)
                    .await
                    .is_ok()
                {
                    successful_uploads += 1;
                    successful_images += usize::from(is_image);
                } else {
                    failed_uploads += 1;
                }
            } else {
                failed_uploads += 1;
            }
        }
    }
    let clean = crate::core::sanitize(&clean);
    FinalMedia {
        clean,
        attempted: uploaded,
        uploaded: successful_uploads,
        images: successful_images,
        failed: failed_uploads,
    }
}

impl Bridge {
    pub(super) async fn process(
        &self,
        event: &Event,
        context: &str,
        conversation: &ConversationSlot,
        turn: Option<Arc<MatrixTurn>>,
        sink: &dyn Sink,
        source: HumanInput,
    ) -> Result<()> {
        let command_text = source.command_text(&event.text);
        let mut command = command_text
            .split_whitespace()
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let receipt = if event.platform == "mattermost" {
            self.mattermost_receipts
                .as_ref()
                .map(|store| {
                    Ok::<_, anyhow::Error>((
                        store,
                        crate::mattermost_receipts::Scope::new(event, sink)?,
                    ))
                })
                .transpose()?
        } else {
            None
        };
        if let Some((store, scope)) = &receipt {
            if store.seen(scope)? {
                // WebSocket replay is not permission to execute a turn again.
                return Ok(());
            }
            if command == "/recover" {
                if command_text.split_whitespace().count() != 1 {
                    return sink
                        .emit(
                            json!({"type":"notice","text":"Usage: /recover (without arguments)."}),
                        )
                        .await;
                }
                return store.recover(scope, sink).await;
            }
        } else if event.platform == "mattermost" && command == "/recover" {
            return sink
                .emit(json!({"type":"notice","text":"Mattermost reply recovery is not enabled."}))
                .await;
        }
        let handoff_enabled = self.handoff_enabled(event);
        let portable_text = matches!(source, HumanInput::Chat)
            && !command.is_empty()
            && !command.starts_with('/')
            && event.images.is_empty();
        if handoff_enabled
            && portable_text
            && let Some(attempt) = conversation.handoff_control.begin()
        {
            return self
                .carry_context(event, context, conversation, sink, attempt, receipt)
                .await;
        }
        // This bridge-owned command doesn't open or switch the backend. It
        // still supersedes Telegram's previous interactive view.
        if matches!(command.as_str(), "/bridge-config" | "/bridge_config") {
            if event.platform == "telegram" {
                conversation.lock().await.model_menu = None;
            }
            let args: Vec<_> = command_text.split_whitespace().skip(1).collect();
            let text = self.bridge_config_menu(&event.platform, context, &args)?;
            let kind = if event.platform == "matrix" { "notice" } else { "response" };
            return sink.emit(json!({"type":kind,"text":text,"configurationMenu":true})).await;
        }
        let cancel_dispatch = if command == "/cancel" {
            if let Some(turn) = &turn {
                Some(turn.cancel_dispatch.lock().await)
            } else {
                None
            }
        } else {
            None
        };
        let mut state = conversation.lock().await;
        // A new chat operation supersedes buttons tied to the previous view.
        state.model_menu = None;
        if matches!(event.platform.as_str(), "matrix" | "cli") {
            state.last_activity = Instant::now();
        }
        let argument = command_text
            .split_once(char::is_whitespace)
            .map(|(_, tail)| tail.trim())
            .unwrap_or("");
        if !matches!(command.as_str(), "/m" | "/mirror") && state.mirror.take().is_some() {
            sink.emit(json!({"type":"response","text":"Mirror mode stopped."}))
                .await?;
        }
        if matches!(source, HumanInput::WebCommands) && command_text.starts_with('/') {
            let normalized = command_text.to_lowercase();
            let name = normalized
                .strip_prefix('/')
                .unwrap_or("")
                .split(' ')
                .next()
                .unwrap_or("");
            if matches!(
                name,
                "p" | "projects"
                    | "s"
                    | "sessions"
                    | "m"
                    | "mirror"
                    | "r"
                    | "reload"
                    | "d"
                    | "detach"
            ) {
                if !self.picker_enabled(&event.platform) {
                    return sink.emit(json!({"type":"response","text":format!("Unknown command: {}. Try /help",event.text)})).await;
                }
                command = format!("/{name}");
            } else if !matches!(
                normalized.as_str(),
                "/status" | "/help" | "/h" | "/clear" | "/reset" | "/cancel"
            ) {
                let commands = if let Some(client) = &state.client {
                    client.commands().await
                } else {
                    vec![]
                };
                if commands.iter().any(|command| command["name"] == name) {
                    command.clear();
                } else {
                    return sink.emit(json!({"type":"response","text":format!("Unknown command: {}. Try /help",event.text)})).await;
                }
            }
        }
        if command == "/cancel" {
            if event.platform == "mattermost" {
                if !argument.is_empty() {
                    return sink
                        .emit(
                            json!({"type":"response","text":"Usage: /cancel (without arguments)."}),
                        )
                        .await;
                }
                if state.client.is_none() {
                    let text = if boolean(&self.config["mattermost"], "threadIsolation") {
                        "No open session in this thread."
                    } else {
                        "No open session in this channel."
                    };
                    return sink.emit(json!({"type":"response","text":text})).await;
                }
            }
            if event.platform == "matrix" {
                let Some(turn) = &turn else {
                    return sink
                        .emit(json!({"type":"notice","text":"No active prompt in this thread."}))
                        .await;
                };
                if !conversation
                    .matrix_admission
                    .lock()
                    .unwrap()
                    .turn
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, turn))
                {
                    return sink
                        .emit(json!({"type":"notice","text":"No active prompt in this thread."}))
                        .await;
                }
                if turn.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    return sink.emit(json!({"type":"notice","text":"Cancellation is already pending for this thread."})).await;
                }
            }
            if let Some(client) = &state.client
                && let Err(error) = client.cancel().await
            {
                if event.platform != "matrix" {
                    return Err(error);
                }
                return sink.emit(json!({"type":"notice","text":"Cancellation failed; the active prompt remains running."})).await;
            }
            if let Some(turn) = &turn {
                turn.cancelled
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            drop(cancel_dispatch);
            return sink
                .emit(json!({"type":"response","text":"Cancellation requested."}))
                .await;
        }
        if command == "/status" {
            let mut text = if matches!(event.platform.as_str(), "matrix" | "cli") {
                format!(
                    "Backend: {}\nMessages: {}\nInput/output chars: {}/{}",
                    self.selected(&event.platform, context)?,
                    state.message_count,
                    state.input_chars,
                    state.output_chars
                )
            } else if state.client.is_none() {
                if event.platform == "mattermost"
                    && boolean(&self.config["mattermost"], "threadIsolation")
                    && !event.thread.is_empty()
                    && self.has_persisted(&event.platform, context)?
                {
                    "This thread has a saved session. Address the bot with /resume to reopen it without starting a prompt.".to_owned()
                } else {
                    "No active session.".to_owned()
                }
            } else {
                crate::core::session_status(
                    state.message_count,
                    state.input_chars,
                    state.output_chars,
                    state.created_at.elapsed(),
                    state.last_activity.elapsed(),
                )
            };
            if let Some((store, scope)) = &receipt {
                text.push_str("\n\n");
                text.push_str(store.status(scope)?);
            }
            return sink.emit(json!({"type":"response","text":text})).await;
        }
        if event.platform == "matrix" && matches!(command.as_str(), "/help" | "/h") {
            return sink
                .emit(json!({"type":"notice","text":matrix_command_menu()}))
                .await;
        }
        if event.platform != "matrix"
            && matches!(command.as_str(), "/help" | "/h" | "/commands")
            && argument.is_empty()
        {
            let text = if event.platform == "cli" {
                "Commands: /help /status /backend /bridge-config /model /models /effort /mode /cancel /compact /commands /clear /reset /restart; picker: /p /s /r /d /m".to_owned()
            } else {
                self.shared_help(event, &state).await
            };
            return sink.emit(json!({"type":"response","text":text})).await;
        }
        if state.client.as_ref().is_some_and(Client::accepts_followups) {
            if event.platform == "matrix" && !command_text.starts_with('/') {
                if turn
                    .as_ref()
                    .is_some_and(|turn| turn.cancelled.load(std::sync::atomic::Ordering::SeqCst))
                {
                    return sink.emit(json!({"type":"response","text":"Sorry, the backend did not accept your additional message."})).await;
                }
                state.message_count += 1;
                state.input_chars += event.text.encode_utf16().count();
                let client = state.client.clone().unwrap();
                drop(state);
                if client
                    .forward_content(&event.text, event.images.clone())
                    .await
                    .is_err()
                {
                    sink.emit(json!({"type":"response","text":"Sorry, the backend did not accept your additional message."})).await?;
                } else if client.queues_followups() {
                    sink.emit(json!({"type":"notice","text":"Additional message queued for this session after the current request. Unsubmitted queued messages are discarded on cancellation, non-successful completion or disconnect."})).await?;
                }
                return Ok(());
            }
            return sink.emit(json!({"type":"response","text":"A request is already running in this thread."})).await;
        }
        if event.platform == "mattermost" && command == "/resume" {
            let text = if !boolean(&self.config["mattermost"], "threadIsolation")
                || event.thread.is_empty()
            {
                "Resume requires an isolated Mattermost thread."
            } else if !argument.is_empty() {
                "Usage: /resume (without a session ID)."
            } else {
                let backend = self.selected(&event.platform, context)?;
                let Some(saved) = self.store.get(&event.platform, context, &backend)? else {
                    return sink.emit(json!({"type":"response","text":"No saved session is bound to this thread."})).await;
                };
                if let Some(client) = state
                    .client
                    .as_ref()
                    .filter(|client| !client.acp_transport_closed())
                {
                    if state.backend != backend
                        || client.session_id().await.as_deref() != Some(saved.session_id.as_str())
                    {
                        bail!("Active session does not match the saved thread binding");
                    }
                    "This thread's saved session is already active."
                } else {
                    self.open_session(
                        &event.platform,
                        context,
                        &backend,
                        &mut state,
                        SessionOpen::Resume(saved),
                    )
                    .await?;
                    "Saved session resumed."
                }
            };
            return sink.emit(json!({"type":"response","text":text})).await;
        }
        if matches!(command.as_str(), "/clear" | "/reset" | "/d" | "/detach") {
            let backend = self.selected(&event.platform, context)?;
            conversation.handoff_control.clear();
            state.handoff = Default::default();
            let had_session = matches!(event.platform.as_str(), "matrix" | "cli")
                || state.client.is_some()
                || self
                    .store
                    .get(&event.platform, context, &backend)?
                    .is_some();
            self.revoke_local_client(&event.platform, context);
            let mut backend_delete_confirmed = false;
            if let Some(client) = state.client.take() {
                let deletion = async {
                    if matches!(command.as_str(), "/clear" | "/reset") {
                        client.delete_session().await?;
                        backend_delete_confirmed = true;
                    } else {
                        client.close_session().await?;
                    }
                    Result::<()>::Ok(())
                }
                .await;
                let _ = client.shutdown().await;
                // Source clear/reset discards the local binding even if backend
                // deletion fails. Detach retains its existing error behavior.
                if !matches!(command.as_str(), "/clear" | "/reset") {
                    deletion?;
                }
            } else if matches!(command.as_str(), "/clear" | "/reset") {
                backend_delete_confirmed = self
                    .clear_stored(&event.platform, context, &backend)
                    .await?;
            }
            self.store
                .remove(&event.platform, context, Some(&backend))?;
            if !matches!(event.platform.as_str(), "matrix" | "cli") {
                state.message_count = 0;
                state.input_chars = 0;
                state.output_chars = 0;
            }
            let text = if event.platform != "matrix" && !had_session {
                "No active session."
            } else if !backend_delete_confirmed
                && (event.platform == "telegram"
                    || (event.platform == "mattermost"
                        && matches!(command.as_str(), "/clear" | "/reset")))
            {
                "Local session reset. The backend did not confirm deletion of previous history, which may remain; the next message will start a fresh session."
            } else {
                "Session cleared. Next message will start a fresh session."
            };
            if matches!(event.platform.as_str(), "matrix" | "cli") {
                sink.emit(json!({"type":"session_state","state":"cleared"}))
                    .await?;
                return sink.emit(json!({"type":"response","text":text})).await;
            }
            sink.emit(json!({"type":"response","text":text})).await?;
            sink.emit(json!({"type":"session_state","state":"cleared"}))
                .await?;
            return Ok(());
        }
        if command == "/backend" {
            let arguments: Vec<_> = argument.split_whitespace().collect();
            if arguments.is_empty()
                || (arguments.len() == 1 && matches!(arguments[0], "status" | "list"))
            {
                let mut configured = Vec::new();
                let mut unavailable = Vec::new();
                for name in CHAT_BACKENDS {
                    match self.backend_switch_status(name) {
                        Ok(()) => configured.push(name),
                        Err(issue) => unavailable.push(format!("{name} ({})", issue.status())),
                    }
                }
                let selected = self.selected(&event.platform, context)?;
                let selected = if CHAT_BACKENDS.contains(&selected.as_str()) {
                    selected.as_str()
                } else {
                    "unrecognized"
                };
                let describe = |names: &[&str]| {
                    if names.is_empty() { "none".into() } else { names.join(", ") }
                };
                let unavailable_names: Vec<_> = unavailable.iter().map(String::as_str).collect();
                let mut text = format!(
                    "Backend: {selected}\nConfigured (not verified): {}\nUnavailable: {}",
                    describe(&configured),
                    describe(&unavailable_names)
                );
                if handoff_enabled && let Some(target) = conversation.handoff_control.queued() {
                    text.push_str(&format!(
                        "\nContext handoff to {target} queued for your next text message."
                    ));
                }
                let kind = if event.platform == "matrix" { "notice" } else { "response" };
                return sink
                    .emit(json!({"type":kind,"text":text}))
                    .await
                    .map_err(|error| error.context(BackendReplyDelivery::Status));
            }
            if let [target, "--carry"] = arguments.as_slice() {
                if !matches!(source, HumanInput::Chat) || !event.images.is_empty() {
                    return sink.emit(json!({"type":"response","text":"Send the context handoff command as plain text without attachments."})).await;
                }
                if !handoff_enabled {
                    return sink.emit(json!({"type":"response","text":"Context handoff must be enabled, with exactly one allowed user and an isolated thread where applicable."})).await;
                }
                if self.store.get(&event.platform, context, target)?.is_some() {
                    return sink.emit(json!({"type":"response","text":"The target already has a saved session. Use ordinary /backend selection to resume it without replacing its history."})).await;
                }
                self.handoff_workspace(&event.platform, context, &state, target).await?;
                conversation.handoff_control.enqueue((*target).into());
                if sink.emit_handoff_queue(&format!("Context handoff to {target} queued for your next text message.")).await.is_err() {
                    // The work gate still excludes a consuming turn, but a
                    // cancellation may already have removed this queue.
                    conversation.handoff_control.clear();
                    return sink.emit(json!({"type":"response","text":"The queue confirmation could not be confirmed; no context handoff is queued. The previous backend is still selected."})).await;
                }
                return Ok(());
            }
            conversation.handoff_control.clear();
            if arguments.len() != 1 {
                return Err(BackendSwitchIssue::Usage.into());
            }
            self.backend_switch_status(arguments[0])?;
        }
        let backend = if command == "/backend" {
            argument.to_owned()
        } else {
            self.selected(&event.platform, context)?
        };
        if [
            "/p",
            "/projects",
            "/s",
            "/sessions",
            "/r",
            "/reload",
            "/m",
            "/mirror",
        ]
        .contains(&command.as_str())
        {
            if (matches!(command.as_str(), "/r" | "/reload")
                || (matches!(command.as_str(), "/s" | "/sessions") && !argument.is_empty()))
                && conversation.handoff_control.queued().is_some()
            {
                conversation.handoff_control.clear();
                state.handoff = Default::default();
                sink.emit(json!({"type":"response","text":"Queued context handoff cleared before changing or reloading the session. Finish a new text turn to queue another handoff."})).await?;
            }
            return self
                .picker(event, context, &command, argument, &mut state, sink)
                .await;
        }
        if event.platform == "matrix"
            && ![
                "/backend", "/model", "/models", "/effort", "/mode", "/agent", "/config",
                "/restart",
            ]
            .contains(&command.as_str())
        {
            let _ = sink.emit(json!({"type":"thinking"})).await;
        }
        if state.backend != backend {
            self.revoke_local_client(&event.platform, context);
        }
        let preserve_web_binding = event.platform == "web"
            && sink.preserve_established_web_session()
            && self
                .store
                .get(&event.platform, context, &backend)?
                .is_some();
        let mut client = if command == "/backend"
            && backend == "pi"
            && (state.backend != backend || state.client.is_none())
        {
            let stored = self.store.get(&event.platform, context, &backend)?;
            self.open_session(
                &event.platform,
                context,
                &backend,
                &mut state,
                SessionOpen::Select(stored),
            )
            .await
            .context(RequestStage::OpenSession)?
        } else {
            self.open(&event.platform, context, &backend, &mut state)
                .await
                .context(RequestStage::OpenSession)?
        };
        if event.platform == "matrix"
            && matches!(
                command.as_str(),
                "/model" | "/models" | "/effort" | "/mode" | "/agent" | "/commands"
            )
        {
            let text = matrix_session_control(&client, &command, argument).await?;
            return sink.emit(json!({"type":"notice","text":text})).await;
        }
        if command == "/backend" {
            return sink
                .emit(json!({"type":"response","text":format!("Backend selected: {backend}")}))
                .await
                .map_err(|error| error.context(BackendReplyDelivery::Selected));
        }
        if ["/model", "/models", "/effort", "/mode", "/agent", "/config"]
            .contains(&command.as_str())
        {
            const MODEL_UNAVAILABLE: &str =
                "Model settings are unavailable for the active backend session.";
            let telegram_models = event.platform == "telegram"
                && matches!(command.as_str(), "/model" | "/models");
            let verified_session = if telegram_models {
                let session = client.session_id().await.unwrap_or_default();
                if !client.model_session_available(&session).await {
                    return sink
                        .emit(json!({"type":"response","text":MODEL_UNAVAILABLE}))
                        .await;
                }
                Some(session)
            } else {
                None
            };
            let options = client.config_options().await;
            let kind = if command == "/effort" {
                "thought_level"
            } else {
                "model"
            };
            if matches!(command.as_str(), "/mode" | "/agent") {
                if !argument.is_empty() && !["list", "status"].contains(&argument) {
                    client.set_mode(argument).await?;
                }
                return sink
                    .emit(json!({"type":"response","text":client.modes().await.to_string()}))
                    .await;
            }
            if command == "/config" {
                let mut args = argument.split_whitespace();
                if let (Some(id), Some(value)) = (args.next(), args.next()) {
                    client.set_option(id, value).await?;
                }
            } else if !argument.is_empty() && !["list", "status"].contains(&argument) {
                let option = if command == "/effort" {
                    effort_config_option(&options)
                } else {
                    options.iter().find(|item| item["id"] == kind || item["category"] == kind)
                }
                .context("ACP does not advertise this option")?;
                client
                    .set_option(option["id"].as_str().unwrap_or(kind), argument)
                    .await?;
            }
            let options = client.config_options().await;
            if command == "/model" && matches!(event.platform.as_str(), "slack" | "discord" | "mattermost") {
                for text in model_settings_messages(&options, &client.modes().await) {
                    sink.emit(json!({"type":"response","text":text})).await?;
                }
                return Ok(());
            }
            let telegram_picker = telegram_models && command == "/model";
            if telegram_picker && event.direct && argument.is_empty()
                && self.config["telegram"]["nativeCommands"] == true
                && let Some(session) = verified_session
                && super::model_menu::offer(&mut state, event, &client, session, &options, sink).await
            {
                return Ok(());
            }
            let text = if telegram_models && client.acp_transport_closed() {
                MODEL_UNAVAILABLE.into()
            } else if telegram_picker {
                telegram_model_view(&options)
            } else {
                serde_json::to_string(&options)?
            };
            return sink.emit(json!({"type":"response","text":text})).await;
        }
        if command == "/restart" {
            return sink
                .emit(json!({"type":"response","text":"Restart is not enabled."}))
                .await;
        }
        state.input_chars += event.text.encode_utf16().count();
        if event.platform != "matrix" {
            sink.emit(json!({"type":"thinking"})).await?;
        }
        let durable_turn = receipt
            .as_ref()
            .map(|(store, scope)| store.begin(scope))
            .transpose()?;
        if handoff_enabled && portable_text {
            state.handoff.start();
        }
        drop(state);
        let local_client = self
            .issue_local_client(event, context, &backend, &client, sink)
            .await;
        #[cfg(not(feature = "agent-network"))]
        let _ = local_client;
        #[cfg(feature = "agent-network")]
        let human_root_ask_budget = crate::delivery::agent_tools::HumanRootAskBudget::new();
        #[cfg(feature = "agent-network")]
        let mut tool_scope = self
            .activate_human_tool_scope(conversation, local_client, &human_root_ask_budget)
            .await;
        let mut retried = false;
        let mut completion_guard = None;
        let (result, tool_results, observation, delivery) = loop {
            if let Some(turn) = &turn {
                let dispatch = turn.cancel_dispatch.lock().await;
                if turn.cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    return sink.emit(json!({"type":"response","text":if retried { "Request cancelled before retrying." } else { "Request cancelled before prompting." }})).await;
                }
                drop(dispatch);
            }
            let submission = self.resolve_human_prompt(&client, event, sink, &backend)
                .await.context(RequestStage::PreparePrompt)?;
            let (result, tool_results, had_activity, observation, delivery) = self
                .prompt_attempt(&client, &submission, sink, None, None)
                .await.map_err(|error| error.context(if client.acp_transport_closed() {
                    RequestStage::ConnectionClosed
                } else {
                    RequestStage::Prompt
                }))?;
            if event.platform == "web" {
                let empty = crate::core::sanitize(&crate::core::media(&result.text, false).1)
                    .trim()
                    .is_empty();
                let normal = result.stop_reason.as_deref() == Some("end_turn");
                let has_markers = [false, true].into_iter().any(|document| {
                    !crate::core::media(&result.text, document).0.is_empty()
                        || !crate::core::media(&tool_results, document).0.is_empty()
                });
                if empty
                    && !has_markers
                    && normal
                    && !had_activity
                    && !result.output.had_server_request
                    && !result.output.output_lost
                    && result.output.raw_chars == 0
                    && result.output.chunks == 0
                    && result.output.tool_calls == 0
                    && event.images.is_empty()
                    && delivery.uploaded == 0
                    && delivery.processed == 0
                {
                    if preserve_web_binding || retried {
                        let message = if preserve_web_binding {
                            "The agent returned no usable reply. Your current session was kept; the message was not resent."
                        } else {
                            let mut state = conversation.lock().await;
                            self.revoke_local_client(&event.platform, context);
                            self.store
                                .remove(&event.platform, context, Some(&backend))?;
                            if let Some(previous) = state.client.take() {
                                let _ = previous.shutdown().await;
                            }
                            *state = Conversation::default();
                            drop(state);
                            sink.emit(json!({"type":"session_state","state":"stale-invalidated"}))
                                .await?;
                            "The AI service completed without returning a usable response. Please try again."
                        };
                        let delivered = sink.emit(json!({"type":"error","message":message})).await;
                        let mut observation = observation;
                        observation["failed"] = true.into();
                        observation["usableOutput"] = false.into();
                        observation["deliveredChars"] = 0.into();
                        observation["uploadedImages"] = 0.into();
                        observation["deliveryFailed"] = delivered.is_err().into();
                        crate::debug_log::observation(&observation);
                        let _ = sink.emit(observation).await;
                        return delivered;
                    }
                    let mut observation = observation;
                    observation["retry"] = true.into();
                    observation["deliveredChars"] = 0.into();
                    observation["uploadedImages"] = 0.into();
                    crate::debug_log::observation(&observation);
                    let _ = sink.emit(observation).await;
                    let mut state = conversation.lock().await;
                    self.revoke_local_client(&event.platform, context);
                    self.store
                        .remove(&event.platform, context, Some(&backend))?;
                    if let Some(previous) = state.client.take() {
                        let _ = previous.shutdown().await;
                    }
                    *state = Conversation::default();
                    client = self
                        .open(&event.platform, context, &backend, &mut state)
                        .await.context(RequestStage::OpenSession)?;
                    state.input_chars += event.text.encode_utf16().count();
                    drop(state);
                    let local = self
                        .issue_local_client(event, context, &backend, &client, sink)
                        .await;
                    #[cfg(feature = "agent-network")]
                    {
                        drop(tool_scope.take());
                        tool_scope = self
                            .activate_human_tool_scope(conversation, local, &human_root_ask_budget)
                            .await;
                    }
                    #[cfg(not(feature = "agent-network"))]
                    let _ = local;
                    retried = true;
                    continue;
                }
                break (result, tool_results, observation, delivery);
            }
            if event.platform != "matrix" {
                break (result, tool_results, observation, delivery);
            }
            completion_guard = if let Some(turn) = &turn {
                Some(turn.cancel_dispatch.lock().await)
            } else {
                None
            };
            if turn
                .as_ref()
                .is_some_and(|turn| turn.cancelled.load(std::sync::atomic::Ordering::SeqCst))
                || result.stop_reason.as_deref() == Some("cancelled")
            {
                return finish_response(sink, "Request cancelled.", observation, delivery.uploaded)
                    .await;
            }
            if command_text.split_whitespace().next() == Some("/compact") {
                let transport = client.transport_name();
                let text = if result.stop_reason.as_deref() == Some("end_turn") {
                    format!("Compaction completed for this {transport} session.")
                } else {
                    format!(
                        "Compaction was not confirmed by {transport} (stop reason: {}).",
                        result
                            .stop_reason
                            .as_deref()
                            .filter(|reason| !reason.is_empty())
                            .unwrap_or("unknown")
                    )
                };
                return finish_response(sink, &text, observation, delivery.uploaded).await;
            }
            if let Some(reason) = result
                .stop_reason
                .as_deref()
                .filter(|reason| !reason.is_empty())
                && reason != "end_turn"
            {
                return finish_response(
                    sink,
                    &format!(
                        "{} stopped without normal completion ({reason}).",
                        client.transport_name()
                    ),
                    observation,
                    delivery.uploaded,
                )
                .await;
            }
            let clean = crate::core::sanitize(&crate::core::media(&result.text, false).1);
            let has_markers = [false, true].into_iter().any(|document| {
                !crate::core::media(&result.text, document).0.is_empty()
                    || !crate::core::media(&result.output.tool_results, document)
                        .0
                        .is_empty()
            });
            if !clean.is_empty() || has_markers || result.output.image_count > 0 {
                break (result, tool_results, observation, delivery);
            }
            // A quiet Matrix turn can have taken effect despite producing no reply.
            // Keep its binding so a follow-up can resolve the outcome.
            return finish_response(
                sink,
                "The ACP backend completed without returning a usable response. You can send a follow-up in this conversation.",
                observation,
                delivery.uploaded,
            )
            .await;
        };
        let _completion_guard = completion_guard;
        let mut state = conversation.lock().await;
        state.message_count += 1;
        if matches!(event.platform.as_str(), "matrix" | "cli") {
            state.output_chars += result.text.encode_utf16().count();
        }
        state.last_activity = Instant::now();
        let FinalMedia { clean, attempted: uploaded, uploaded: successful_uploads, images: successful_images, failed: failed_uploads } =
            deliver_final_media(&client, sink, &result.text, &tool_results, delivery).await;
        let completed_answer =
            !clean.trim().is_empty() && result.stop_reason.as_deref() == Some("end_turn");
        if handoff_enabled && portable_text && completed_answer && !result.output.output_lost {
            state.handoff.complete(&event.text, &clean);
        }
        if !matches!(event.platform.as_str(), "matrix" | "cli") {
            state.output_chars += clean.encode_utf16().count();
        }
        let text = if (event.platform == "matrix" && clean.is_empty())
            || (event.platform != "matrix" && clean.trim().is_empty())
        {
            (if result.stop_reason.as_deref() == Some("cancelled") {
                "Request cancelled."
            } else if successful_uploads > 0 {
                ""
            } else if !uploaded.is_empty()
                || result.output.image_count > 0
                || result.output.had_tool_activity
            {
                "Sorry, the ACP backend completed without returning a usable response. Please try again."
            } else {
                "The AI returned no text response."
            })
            .to_owned()
        } else if matches!(event.platform.as_str(), "telegram" | "mattermost")
            && result.stop_reason.as_deref() == Some("cancelled")
        {
            format!("Partial response (cancelled): {clean}\nRequest cancelled.")
        } else {
            clean
        };
        let mut observation = observation;
        observation["uploadedMedia"] = successful_uploads.into();
        observation["uploadFailures"] = failed_uploads.into();
        if let Some(turn) = durable_turn {
            drop(state);
            let outcome = match result.stop_reason.as_deref() {
                Some("cancelled") => crate::mattermost_receipts::Outcome::Cancelled,
                Some("end_turn") => crate::mattermost_receipts::Outcome::Completed,
                _ => crate::mattermost_receipts::Outcome::Stopped,
            };
            let result = turn.finish(outcome, &text, sink).await;
            return observe_response(sink, &text, observation, successful_images, result).await;
        }
        if completed_answer {
            sink.finish_typing().await;
            let result = sink.emit_final_answer(&text).await;
            observe_response(sink, &text, observation, successful_images, result).await
        } else {
            finish_response(sink, &text, observation, successful_images).await
        }
    }
}

#[cfg(test)]
mod provenance_tests {
    use super::HumanInput;

    #[test]
    fn attachment_data_never_supplies_bridge_command_text() {
        let caption = "Please summarize the attached meeting notes.";
        assert_eq!(HumanInput::Attachment.command_text(caption), "");
        assert_eq!(HumanInput::Chat.command_text(caption), caption);
        assert_eq!(HumanInput::WebCommands.command_text(caption), caption);
    }
}
