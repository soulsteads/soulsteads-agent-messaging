//! One resolved backend prompt attempt shared by human and peer entry points.

use super::{
    Bridge, Event, InlineDelivery, PromptInteraction, PromptPresentation, ResolvedPrompt, Sink,
    WorkspaceToolApprovals, deliver_inline, present_update,
};
use crate::backend::{Client, PromptControl};
use anyhow::{Result, bail};
use serde_json::{Value, json};

/// A missing global setting must preserve the old no-disclosure default.
/// The explicitly enabled legacy Telegram/OpenCode setting is still an opt-in
/// for that one backend; either explicit opt-out wins over it.
fn chat_command_preview(options: &Value, platform: &str, backend: &str) -> bool {
    let global = options["showCommandPreview"].as_bool();
    let legacy = if platform == "telegram" && backend == "opencode" {
        options["showOpenCodeCommandPreview"].as_bool()
    } else {
        None
    };
    global != Some(false) && legacy != Some(false) && (global == Some(true) || legacy == Some(true))
}

#[cfg(test)]
#[test]
fn grouped_command_preview_requires_explicit_opt_in() {
    for platform in [
        "matrix",
        "mattermost",
        "telegram",
        "discord",
        "slack",
        "whatsapp",
    ] {
        for backend in ["pi", "opencode", "codex"] {
            assert!(!chat_command_preview(&json!({}), platform, backend));
            assert!(!chat_command_preview(
                &json!({"showArguments":true}),
                platform,
                backend
            ));
            assert!(chat_command_preview(
                &json!({"showCommandPreview":true}),
                platform,
                backend
            ));
            assert!(!chat_command_preview(
                &json!({"showCommandPreview":false,"showOpenCodeCommandPreview":true}),
                platform,
                backend
            ));
            assert_eq!(
                chat_command_preview(
                    &json!({"showOpenCodeCommandPreview":true}),
                    platform,
                    backend
                ),
                platform == "telegram" && backend == "opencode"
            );
            assert_eq!(
                chat_command_preview(
                    &json!({"showCommandPreview":true,"showOpenCodeCommandPreview":false}),
                    platform,
                    backend
                ),
                platform != "telegram" || backend != "opencode"
            );
        }
    }
}

impl Bridge {
    pub(super) async fn resolve_human_prompt<'a>(
        &'a self,
        client: &'a Client,
        event: &'a Event,
        sink: &dyn Sink,
        backend: &str,
    ) -> Result<ResolvedPrompt<'a>> {
        let session = client.session_id().await;
        let permissions = matches!(event.platform.as_str(), "matrix" | "telegram")
            && self.config[&event.platform]["interactivePermissions"] == true
            && !event.id.is_empty()
            && !event.user.is_empty()
            && !event.room.is_empty()
            && session
                .as_deref()
                .is_some_and(|session| !session.is_empty());
        let forms = event.platform == "matrix"
            && self.config["matrix"]["interactiveQuestions"] != false
            && !event.id.is_empty()
            && !event.user.is_empty()
            && !event.room.is_empty();
        let interaction = PromptInteraction {
            permissions,
            forms,
            scope: (permissions || forms)
                .then(|| self.permission_scope(event, sink, client.working_directory())),
        };
        let presentation = PromptPresentation {
            live_updates: true,
            tool_messages: self.config["toolMessages"].clone(),
            platform: event.platform.clone(),
            terminal_thread: self.config["matrix"]["terminalThread"].clone(),
            matrix_full_paths: self.config["matrix"]["showFullPaths"] == true,
            workspace_teams: false,
            chat_tool_groups: matches!(
                event.platform.as_str(),
                "matrix" | "mattermost" | "telegram" | "discord" | "slack" | "whatsapp"
            )
            .then_some(chat_command_preview(
                &self.config["toolMessages"],
                &event.platform,
                backend,
            )),
        };
        Ok(ResolvedPrompt::human(
            &event.text,
            &event.images,
            interaction,
            presentation,
        ))
    }
    pub(super) async fn resolve_workspace_prompt<'a>(
        &'a self,
        _client: &'a Client,
        event: &'a Event,
        tool_approvals: bool,
        workspace_teams: bool,
    ) -> Result<ResolvedPrompt<'a>> {
        let permissions = tool_approvals;
        Ok(ResolvedPrompt::human(
            &event.text,
            &event.images,
            PromptInteraction {
                permissions,
                forms: false,
                scope: None,
            },
            PromptPresentation {
                live_updates: true,
                tool_messages: self.config["toolMessages"].clone(),
                platform: "workspace".into(),
                terminal_thread: Value::Null,
                matrix_full_paths: false,
                workspace_teams,
                chat_tool_groups: None,
            },
        ))
    }
    pub(super) async fn prompt_attempt(
        &self,
        client: &Client,
        submission: &ResolvedPrompt<'_>,
        sink: &dyn Sink,
        control: Option<&PromptControl>,
        workspace_approvals: Option<&dyn WorkspaceToolApprovals>,
    ) -> Result<(crate::acp::Response, String, bool, Value, InlineDelivery)> {
        use futures_util::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
        if !submission.source.admits_human_brokers()
            && (submission.interaction.permissions
                || submission.interaction.forms
                || submission.interaction.scope.is_some()
                || submission.presentation.live_updates
                || !submission.presentation.tool_messages.is_null()
                || !submission.presentation.terminal_thread.is_null()
                || submission.presentation.workspace_teams
                || submission.presentation.matrix_full_paths
                || submission.presentation.chat_tool_groups.is_some())
        {
            bail!("non-human prompt retained human interaction or presentation authority");
        }
        let (mut permission_requests, _permission_guard) = if submission.interaction.permissions {
            let (requests, guard) = client.permission_handler();
            (Some(requests), Some(guard))
        } else {
            (None, None)
        };
        let (mut form_requests, _form_guard) = if submission.interaction.forms {
            client
                .form_handler()
                .map(|(guard, receiver)| (Some(receiver), Some(guard)))
                .unwrap_or((None, None))
        } else {
            (None, None)
        };
        let mut questions = FuturesUnordered::new();
        let mut approvals = FuturesUnordered::<BoxFuture<'_, ()>>::new();
        let scope = submission.interaction.scope.clone();
        let mut receiver = client.subscribe();
        let prompt = client.prompt_controlled(submission.text, submission.images.to_vec(), control);
        tokio::pin!(prompt);
        let mut captured = String::new();
        let mut presentation_lost = false;
        let mut delivery = InlineDelivery::default();
        let mut presenter = crate::tools::TurnPresenter::new(
            submission.presentation.tool_messages.clone(),
            &submission.presentation.platform,
            submission.presentation.terminal_thread.clone(),
        )
        .with_workspace_teams(submission.presentation.workspace_teams)
        .with_matrix_full_paths(submission.presentation.matrix_full_paths)
        .with_chat_tool_groups(submission.presentation.chat_tool_groups);
        let result = {
            let (finish_presentation, mut prompt_finished) = tokio::sync::oneshot::channel();
            // Progress and broker notices can contend for the same connector send lock.
            // Poll this ordered presentation lane alongside the brokers, not inside
            // a select branch that would stop polling the current lock holder.
            let present = async {
                loop {
                    let update = tokio::select! {
                        biased;
                        _ = &mut prompt_finished => break,
                        update = receiver.recv() => update,
                    };
                    match update {
                        Ok(update) => {
                            if submission.presentation.live_updates {
                                deliver_inline(
                                    client,
                                    sink,
                                    &mut delivery,
                                    update["collectorImageCount"].as_u64().unwrap_or(0) as usize,
                                )
                                .await;
                                present_update(sink, &update, &mut captured, &mut presenter).await;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            let first_overflow = !presentation_lost;
                            presentation_lost = true;
                            if first_overflow && submission.presentation.live_updates {
                                let _ = sink.emit(json!({"type":"error","message":"Activity stream overflow; final response remains intact."})).await;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            };
            tokio::pin!(present);
            let (result, prompt_settled) = loop {
                tokio::select! {
                    result = &mut prompt => break (result, true),
                    // Before finish_presentation is sent, only channel closure can end this lane.
                    () = &mut present => break (Err(anyhow::anyhow!("ACP update channel closed")), false),
                    request = async { match form_requests.as_mut() { Some(requests) => requests.recv().await, None => std::future::pending().await } } => {
                        if let (Some(request), Some(scope)) = (request, scope.as_ref()) {
                            questions.push(self.questions.request(scope.clone(), request.form, request.current, request.reply, sink));
                        } else { form_requests = None; }
                    }
                    Some(()) = questions.next(), if !questions.is_empty() => {}
                    request = async { match permission_requests.as_mut() { Some(requests) => requests.recv().await, None => std::future::pending().await } } => {
                        if let Some(request) = request {
                            if let Some(workspace) = workspace_approvals {
                                approvals.push(workspace.request(request, client.working_directory().to_owned()));
                            } else if let Some(scope) = scope.as_ref() {
                                approvals.push(Box::pin(self.permissions.request(scope.clone(), request, sink)));
                            } else {
                                permission_requests = None;
                            }
                        } else { permission_requests = None; }
                    }
                    _ = approvals.next(), if !approvals.is_empty() => {},
                }
            };
            // Invalidate pending controls and release their send locks before
            // finishing any in-flight presentation and draining buffered updates.
            drop(approvals);
            drop(_permission_guard);
            drop(questions);
            drop(_form_guard);
            if prompt_settled {
                let _ = finish_presentation.send(());
                present.await;
            }
            result
        };
        loop {
            match receiver.try_recv() {
                Ok(update) => {
                    if submission.presentation.live_updates {
                        deliver_inline(
                            client,
                            sink,
                            &mut delivery,
                            update["collectorImageCount"].as_u64().unwrap_or(0) as usize,
                        )
                        .await;
                        present_update(sink, &update, &mut captured, &mut presenter).await;
                    }
                }
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                    if !presentation_lost && submission.presentation.live_updates {
                        let _ = sink.emit(json!({"type":"error","message":"Activity stream overflow; final response remains intact."})).await;
                    }
                    presentation_lost = true;
                }
                Err(_) => break,
            }
        }
        if submission.presentation.live_updates {
            deliver_inline(client, sink, &mut delivery, usize::MAX).await;
            for activity in presenter.finish() {
                let _ = sink.emit(activity).await;
            }
        }
        let (output, stop_reason, model) = client.prompt_observation().await;
        let partial = result
            .as_ref()
            .err()
            .and_then(|error| error.downcast_ref::<crate::native_client::PromptFailure>());
        let clean = result
            .as_ref()
            .map(|response| response.text.as_str())
            .ok()
            .or_else(|| partial.map(|failure| failure.text.as_str()))
            .map(|text| {
                crate::core::sanitize(
                    &crate::core::media(&crate::core::media(text, false).1, true).1,
                )
            })
            .unwrap_or_default();
        let captured_chars = captured.encode_utf16().count();
        let diagnostic = crate::core::diagnostic_counts(
            output.raw_chars,
            captured_chars,
            clean.encode_utf16().count(),
        );
        let observation = json!({"type":"prompt_end","rawChars":output.raw_chars,"capturedChars":captured_chars,"cleanChars":clean.encode_utf16().count(),"chunks":output.chunks,"toolCalls":output.tool_calls,"hadToolActivity":output.had_tool_activity,"hasImages":output.image_count>0,"imageCount":output.image_count,"outputLost":output.output_lost,"presentationLost":presentation_lost,"captureRecovered":captured_chars<output.raw_chars && !clean.is_empty(),"collectorClosed":output.collector_closed,"stopReason":stop_reason,"model":model,"diagnostic":diagnostic,"failed":result.is_err()});
        if result.is_err() {
            let mut observation = observation.clone();
            let delivered = if partial.is_some() && !clean.trim().is_empty() {
                sink.emit(json!({"type":"response","text":clean,"partial":true,"failed":true}))
                    .await
                    .is_ok()
            } else {
                false
            };
            observation["deliveredChars"] = if delivered {
                clean.encode_utf16().count()
            } else {
                0
            }
            .into();
            observation["deliveryFailed"] =
                (partial.is_some() && !clean.trim().is_empty() && !delivered).into();
            observation["uploadedImages"] = delivery.uploaded.into();
            observation["uploadedMedia"] = delivery.uploaded.into();
            observation["uploadFailures"] = delivery.failed.into();
            crate::debug_log::observation(&observation);
            let _ = sink.emit(observation).await;
        }
        let result = result?;
        let had_activity = output.had_tool_activity || output.image_count > 0 || output.output_lost;
        let mut observation = observation;
        observation["uploadFailures"] = delivery.failed.into();
        Ok((
            result,
            output.tool_results,
            had_activity,
            observation,
            delivery,
        ))
    }
}
