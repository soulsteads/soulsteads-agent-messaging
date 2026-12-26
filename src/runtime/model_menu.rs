//! Short-lived model choices for the exact live session that offered them.
use super::{Bridge, Conversation, ConversationSlot, Event, Sink, controls::config_choices};
use crate::backend::Client;
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

const MAX_CHOICES: usize = 24;
const MENU_AGE: Duration = Duration::from_secs(120);

/// A display label and a short, opaque, provider-ready choice handle.
pub struct ModelMenuButton {
    pub label: String,
    pub handle: String,
}

/// Receipt bound to the provider's identity and exact sent menu message.
pub struct ModelMenuReceipt {
    pub installation: String,
    pub message: String,
}

struct Choice {
    handle: String,
    value: String,
}

pub(super) struct PendingModelMenu {
    receipt: ModelMenuReceipt,
    actor: String,
    chat: String,
    thread: String,
    backend: String,
    session: String,
    option: String,
    expires: Instant,
    choices: Vec<Choice>,
}

fn model_option(options: &[serde_json::Value]) -> Option<&serde_json::Value> {
    let mut models = options
        .iter()
        .filter(|o| o["category"] == "model" || o["id"] == "model");
    let model = models.next()?;
    models.next().is_none().then_some(model)
}

fn label(text: &str) -> String {
    let mut len = 0;
    text.chars()
        .filter(|c| !c.is_control())
        .take_while(|c| {
            len += c.len_utf16();
            len <= 60
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

// Read the label from the current option or setter readback. A label from
// the offered menu may include a suggested model ID, not the effective one.
pub(super) fn current_model_label(option: &serde_json::Value, value: &str) -> String {
    config_choices(&option["options"])
        .into_iter()
        .find(|choice| choice["value"] == value)
        .and_then(|choice| choice["name"].as_str())
        .map(label)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| label(value))
}

pub(super) async fn offer(
    state: &mut Conversation,
    event: &Event,
    client: &Client,
    session: String,
    options: &[serde_json::Value],
    sink: &dyn Sink,
) -> bool {
    let Some(model) = model_option(options) else {
        return false;
    };
    let Some(option) = model["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 256)
    else {
        return false;
    };

    let nonce = Uuid::new_v4().simple();
    let mut seen = HashSet::new();
    let mut choices = Vec::new();
    let mut buttons = Vec::new();
    let mut current = None;
    let mut truncated = false;
    for choice in config_choices(&model["options"]) {
        let Some(value) = choice["value"]
            .as_str()
            .filter(|v| !v.is_empty() && v.len() <= 256 && !v.chars().any(char::is_control))
        else {
            continue;
        };
        if !seen.insert(value) {
            continue;
        }
        let mut name = label(choice["name"].as_str().unwrap_or(value));
        if name.is_empty() {
            name = label(value);
        }
        if name.is_empty() {
            continue;
        }
        let selected = model["currentValue"] == value;
        if selected {
            current = Some(name.clone());
        }
        if choices.len() >= MAX_CHOICES {
            truncated = true;
            // Keep the current choice visible even if it is late in the catalog.
            if !selected {
                continue;
            }
            choices.pop();
            buttons.pop();
        }
        let handle = format!("sm:{nonce}:{}", choices.len());
        buttons.push(ModelMenuButton {
            label: if selected {
                format!("✓ {name}")
            } else {
                name
            },
            handle: handle.clone(),
        });
        choices.push(Choice {
            handle,
            value: value.into(),
        });
    }
    if buttons.is_empty() {
        return false;
    }
    let current = current
        .or_else(|| model["currentValue"].as_str().map(label))
        .filter(|label| !label.is_empty());
    let scope = if event.platform == "slack" {
        "thread"
    } else {
        "chat"
    };
    let mut text = format!(
        "Current model: {}\nSelect a model for this {scope}:",
        current.as_deref().unwrap_or("Not reported")
    );
    if truncated {
        text.push_str("\nMore choices are available with /models or /model <id>.");
    }
    if client.acp_transport_closed() {
        return false;
    }
    let Ok(Some(receipt)) = sink.send_model_menu(&text, &buttons).await else {
        return false;
    };
    state.model_menu = Some(PendingModelMenu {
        receipt,
        actor: event.user.clone(),
        chat: event.room.clone(),
        thread: event.thread.clone(),
        backend: state.backend.clone(),
        session,
        option: option.into(),
        expires: Instant::now() + MENU_AGE,
        choices,
    });
    true
}

struct Exclusive<'a>(&'a ConversationSlot);
impl<'a> Exclusive<'a> {
    fn claim(slot: &'a ConversationSlot) -> Option<Self> {
        let mut admission = slot.matrix_admission.lock().unwrap();
        if admission.direct_owner
            || admission.requests != 0
            || admission.control_pending
            || admission.turn.is_some()
        {
            return None;
        }
        admission.direct_owner = true;
        Some(Self(slot))
    }
}
impl Drop for Exclusive<'_> {
    fn drop(&mut self) {
        self.0.matrix_admission.lock().unwrap().direct_owner = false;
    }
}

pub(crate) enum ModelSelection {
    Ignored,
    /// A request or another picker action owns the conversation right now.
    /// Nothing was consumed, so the same menu can be used when it is idle.
    Busy,
    Finished(String),
}

fn reopen(actor: &Event) -> &'static str {
    match actor.platform.as_str() {
        "slack" => "@Bot !model",
        "discord" => "/messaging_model",
        _ => "/model",
    }
}

impl Bridge {
    async fn model_menu_slot(&self, actor: &Event) -> Option<(String, Arc<ConversationSlot>)> {
        if actor.room.is_empty() || actor.user.is_empty() || !self.user_allowed(actor) {
            return None;
        }
        match actor.platform.as_str() {
            "telegram" if actor.direct && self.config["telegram"]["nativeCommands"] == true => {}
            "slack"
                if !actor.direct
                    && !actor.thread.is_empty()
                    && self.config["slack"]["threadIsolation"] == true
                    && self.config["slack"]["nativeModels"] == true => {}
            // A Discord thread has its own channel ID. It is never resolved to its parent.
            "discord" if !actor.direct && actor.thread.is_empty() => {}
            _ => return None,
        }
        let context = self.context(actor);
        let slot = self
            .sessions
            .lock()
            .await
            .get(&format!("{}\0{context}", actor.platform))
            .cloned()?;
        Some((context, slot))
    }

    /// Open a private picker without creating, loading, or replacing a backend session.
    pub(crate) async fn offer_chat_model(&self, actor: &Event, sink: &dyn Sink) -> bool {
        let Some((context, slot)) = self.model_menu_slot(actor).await else {
            return false;
        };
        let Some(_exclusive) = Exclusive::claim(&slot) else {
            return false;
        };
        let Ok(mut state) = slot.try_lock() else {
            return false;
        };
        let Ok(_expiry) = slot.expiry_cleanup.try_lock() else {
            return false;
        };
        let Some(client) = state.client.clone() else {
            return false;
        };
        if self.selected(&actor.platform, &context).ok().as_ref() != Some(&state.backend) {
            return false;
        }
        let session = client.session_id().await.unwrap_or_default();
        if !client.model_session_available(&session).await {
            return false;
        }
        state.model_menu = None;
        let options = client.config_options().await;
        offer(&mut state, actor, &client, session, &options, sink).await
    }

    pub(crate) async fn claim_slack_model_open(&self, actor: &Event, sink: &dyn Sink) -> bool {
        if actor.id.is_empty() || !self.user_allowed(actor) {
            return false;
        }
        {
            let mut seen = self.dedup.lock().await;
            seen.retain(|_, time| time.elapsed() < Duration::from_secs(600));
            let key = format!("slack\0{}", actor.id);
            if seen.len() >= 8192 || seen.contains_key(&key) {
                return false;
            }
            seen.insert(key, Instant::now());
        }
        self.take_rate(actor, sink).await.unwrap_or(false)
    }

    pub(crate) async fn select_chat_model(
        &self,
        actor: &Event,
        installation: &str,
        message: &str,
        handle: &str,
    ) -> ModelSelection {
        let Some((context, slot)) = self.model_menu_slot(actor).await else {
            return ModelSelection::Ignored;
        };
        // This is a direct control, not a synthetic chat message or tool approval.
        let Some(_exclusive) = Exclusive::claim(&slot) else {
            return ModelSelection::Busy;
        };
        let Ok(mut state) = slot.try_lock() else {
            return ModelSelection::Busy;
        };
        let Ok(_expiry) = slot.expiry_cleanup.try_lock() else {
            return ModelSelection::Busy;
        };
        let Some(menu) = state.model_menu.as_ref().filter(|menu| {
            menu.expires > Instant::now()
                && menu.receipt.installation == installation
                && menu.receipt.message == message
                && menu.actor == actor.user
                && menu.chat == actor.room
                && menu.thread == actor.thread
                && menu.backend == state.backend
        }) else {
            return ModelSelection::Ignored;
        };
        let Some(choice) = menu.choices.iter().find(|choice| choice.handle == handle) else {
            return ModelSelection::Ignored;
        };
        let Some(client) = state.client.as_ref() else {
            return ModelSelection::Ignored;
        };
        if client.session_id().await.as_deref() != Some(&menu.session)
            || self.selected(&actor.platform, &context).as_deref().ok() != Some(&menu.backend)
        {
            return ModelSelection::Ignored;
        }
        let option = menu.option.clone();
        let session = menu.session.clone();
        let value = choice.value.clone();
        let client = client.clone();
        // Consume before dispatch. An uncertain outcome must not allow another click to retry.
        state.model_menu = None;
        if !client.model_session_available(&session).await {
            return ModelSelection::Finished(format!(
                "Model menu is no longer active. Open {} again.",
                reopen(actor)
            ));
        }
        let options = client.config_options().await;
        // The menu is already consumed, so a vanished option must be reported
        // instead of leaving the user's click without any response.
        let gone = || {
            ModelSelection::Finished(format!(
                "That model is no longer available. Open {} again.",
                reopen(actor)
            ))
        };
        let Some(model) = model_option(&options).filter(|o| o["id"] == option) else {
            return gone();
        };
        if !config_choices(&model["options"])
            .iter()
            .any(|choice| choice["value"] == value)
        {
            return gone();
        }
        if model["currentValue"] == value {
            let name = current_model_label(model, &value);
            return ModelSelection::Finished(format!("Current model: {name}."));
        }
        match client.set_option(&option, &value).await {
            Ok(confirmed) if confirmed["id"] == option && confirmed["currentValue"] == value => {
                let name = current_model_label(&confirmed, &value);
                ModelSelection::Finished(format!("Model selected for this chat: {name}."))
            }
            _ => ModelSelection::Finished(format!(
                "Model change not confirmed. Open {} to check.",
                reopen(actor)
            )),
        }
    }
}
