//! Short-lived model choices for the exact live session that offered them.
use super::{Bridge, Conversation, ConversationSlot, Event, Sink, controls::config_choices};
use crate::backend::Client;
use std::{
    collections::HashSet,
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
    pub message: i64,
}

struct Choice {
    handle: String,
    label: String,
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
                name.clone()
            },
            handle: handle.clone(),
        });
        choices.push(Choice {
            handle,
            label: name,
            value: value.into(),
        });
    }
    if buttons.is_empty() {
        return false;
    }
    let current = current
        .or_else(|| model["currentValue"].as_str().map(label))
        .filter(|label| !label.is_empty());
    let mut text = format!(
        "Current model: {}\nSelect a model for this chat:",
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
impl Drop for Exclusive<'_> {
    fn drop(&mut self) {
        self.0.matrix_admission.lock().unwrap().direct_owner = false;
    }
}

pub(crate) enum ModelSelection {
    Ignored,
    Finished(String),
}

impl Bridge {
    pub(crate) async fn select_telegram_model(
        &self,
        actor: &Event,
        installation: &str,
        message: i64,
        handle: &str,
    ) -> ModelSelection {
        if actor.platform != "telegram"
            || !actor.direct
            || !self.user_allowed(actor)
            || self.config["telegram"]["nativeCommands"] != true
        {
            return ModelSelection::Ignored;
        }
        let context = self.context(actor);
        let key = format!("telegram\0{context}");
        let Some(slot) = self.sessions.lock().await.get(&key).cloned() else {
            return ModelSelection::Ignored;
        };
        // This is a direct control, not a synthetic chat message or tool approval.
        let _exclusive = {
            let mut admission = slot.matrix_admission.lock().unwrap();
            if admission.direct_owner
                || admission.requests != 0
                || admission.control_pending
                || admission.turn.is_some()
            {
                return ModelSelection::Ignored;
            }
            admission.direct_owner = true;
            Exclusive(&slot)
        };
        let Ok(mut state) = slot.try_lock() else {
            return ModelSelection::Ignored;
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
            || self.selected("telegram", &context).as_deref().ok() != Some(&menu.backend)
        {
            return ModelSelection::Ignored;
        }
        let option = menu.option.clone();
        let session = menu.session.clone();
        let value = choice.value.clone();
        let name = choice.label.clone();
        let client = client.clone();
        let options = client.config_options().await;
        let Some(model) = model_option(&options).filter(|o| o["id"] == option) else {
            return ModelSelection::Ignored;
        };
        if !config_choices(&model["options"])
            .iter()
            .any(|choice| choice["value"] == value)
        {
            return ModelSelection::Ignored;
        }
        // Consume before dispatch. An uncertain outcome must not allow another click to retry.
        state.model_menu = None;
        if !client.model_session_available(&session).await {
            return ModelSelection::Finished(
                "Model menu is no longer active. Open /model again.".into(),
            );
        }
        if model["currentValue"] == value {
            return ModelSelection::Finished(format!("Current model: {name}."));
        }
        match client.set_option(&option, &value).await {
            Ok(confirmed) if confirmed["currentValue"] == value => {
                ModelSelection::Finished(format!("Model selected for this chat: {name}."))
            }
            _ => {
                ModelSelection::Finished("Model change not confirmed. Open /model to check.".into())
            }
        }
    }
}
