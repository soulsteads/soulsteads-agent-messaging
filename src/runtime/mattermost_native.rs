//! Model controls for an existing Mattermost conversation, never a chat turn.
use super::super::{
    Bridge, ConversationSlot, Event, controls::config_choices, model_menu::current_model_label,
};
use crate::connectors::mattermost_native::{Choice, ModelOffer, ModelTarget};
use serde_json::Value;
use std::{collections::HashSet, sync::Arc};

fn model(options: &[Value]) -> Option<&Value> {
    let mut options = options
        .iter()
        .filter(|v| v["category"] == "model" || v["id"] == "model");
    let model = options.next()?;
    options.next().is_none().then_some(model)
}

fn safe_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256 && !id.chars().any(char::is_control)
}

struct SelectionGuard<'a>(&'a ConversationSlot);
impl Drop for SelectionGuard<'_> {
    fn drop(&mut self) {
        self.0.matrix_admission.lock().unwrap().direct_owner = false;
    }
}

impl Bridge {
    async fn mattermost_slot(&self, event: &Event) -> Option<(String, Arc<ConversationSlot>)> {
        if event.platform != "mattermost" || event.thread.is_empty() || !self.user_allowed(event) {
            return None;
        }
        let context = self.context(event);
        let slot = self
            .sessions
            .lock()
            .await
            .get(&format!("mattermost\0{context}"))
            .cloned()?;
        Some((context, slot))
    }

    pub(crate) async fn mattermost_model_offer(
        &self,
        event: &Event,
    ) -> Option<(ModelTarget, ModelOffer)> {
        let (context, slot) = self.mattermost_slot(event).await?;
        let state = slot.try_lock().ok()?;
        let client = state.client.as_ref()?;
        if self.selected("mattermost", &context).ok().as_ref() != Some(&state.backend) {
            return None;
        }
        let session = client.session_id().await.filter(|s| !s.is_empty())?;
        if !client.model_session_available(&session).await {
            return None;
        }
        let options = client.config_options().await;
        let model = model(&options)?;
        let option = model["id"].as_str().filter(|s| safe_id(s))?.to_owned();
        let current = model["currentValue"]
            .as_str()
            .filter(|s| safe_id(s))?
            .to_owned();
        let mut choices = Vec::new();
        let mut seen = HashSet::new();
        let mut truncated = false;
        for entry in config_choices(&model["options"]) {
            let Some(value) = entry["value"].as_str().filter(|s| safe_id(s)) else {
                continue;
            };
            if !seen.insert(value) {
                continue;
            }
            let name = entry["name"]
                .as_str()
                .filter(|n| !n.trim().is_empty() && !n.chars().any(char::is_control))
                .unwrap_or(value);
            let label: String = name.trim().chars().take(60).collect();
            let selected = value == current;
            if choices.len() >= 24 {
                truncated = true;
                if !selected {
                    continue;
                }
                choices.pop();
            }
            choices.push(Choice {
                label,
                value: value.into(),
                selected,
            });
        }
        if choices.is_empty() {
            return None;
        }
        let current_label = choices
            .iter()
            .find(|choice| choice.selected)
            .map(|choice| choice.label.clone())
            .unwrap_or_else(|| current.chars().take(60).collect());
        Some((
            ModelTarget {
                generation: state.created_at,
                backend: state.backend.clone(),
                session,
                option,
                current,
            },
            ModelOffer {
                choices,
                current_label,
                truncated,
            },
        ))
    }

    pub(crate) async fn mattermost_set_model(
        &self,
        event: &Event,
        target: &ModelTarget,
        choice: &Choice,
    ) -> String {
        const STALE: &str = "That model menu is no longer current. Run /messaging_model again.";
        const BUSY: &str = "The thread is busy. Run /messaging_model again when it is idle.";
        let Some((context, slot)) = self.mattermost_slot(event).await else {
            return STALE.into();
        };
        let _guard = {
            let mut owner = slot.matrix_admission.lock().unwrap();
            if owner.direct_owner
                || owner.turn.is_some()
                || owner.control_pending
                || owner.requests != 0
            {
                return BUSY.into();
            }
            owner.direct_owner = true;
            SelectionGuard(&slot)
        };
        let Ok(state) = slot.try_lock() else {
            return BUSY.into();
        };
        if slot.expiry_cleanup.try_lock().is_err() {
            return BUSY.into();
        }
        let Some(client) = state.client.as_ref() else {
            return STALE.into();
        };
        if state.created_at != target.generation
            || state.backend != target.backend
            || self.selected("mattermost", &context).ok().as_ref() != Some(&target.backend)
            || !client.model_session_available(&target.session).await
        {
            return STALE.into();
        }
        let options = client.config_options().await;
        let Some(model) = model(&options)
            .filter(|m| m["id"] == target.option && m["currentValue"] == target.current)
        else {
            return STALE.into();
        };
        if !config_choices(&model["options"])
            .iter()
            .any(|v| v["value"] == choice.value)
        {
            return STALE.into();
        }
        // Re-selecting the marked row must not dispatch a write (some backends
        // reset the model variant on a model write). Do not claim a fresh receipt.
        if choice.value == target.current {
            return "No model change requested. Run /messaging_model to view the choices.".into();
        }
        match client.set_option(&target.option, &choice.value).await {
            Ok(confirmed)
                if confirmed["id"] == target.option
                    && confirmed["currentValue"] == choice.value =>
            {
                format!(
                    "Model selected for this Mattermost thread: {}.",
                    crate::connectors::mattermost_native::literal(&current_model_label(
                        &confirmed,
                        &choice.value,
                    ))
                )
            }
            _ => "Model change not confirmed. Run /messaging_model to check.".into(),
        }
    }
}
