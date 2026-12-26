//! ACP session lifecycle and advertised configuration operations.

use super::{Client, History, Inner, choice_contains, replace_config_options};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::sync::Arc;

impl Client {
    pub async fn close_session(&self) -> Result<()> {
        self.inner.permissions.lock().unwrap().clear();
        let Some(session) = self.session_id().await else {
            return Ok(());
        };
        self.request("session/close", json!({"sessionId":session}))
            .await?;
        self.inner.state.lock().await.session = None;
        Ok(())
    }
    pub async fn delete_session(&self) -> Result<()> {
        self.inner.permissions.lock().unwrap().clear();
        let Some(session) = self.session_id().await else {
            return Ok(());
        };
        self.request("session/close", json!({"sessionId":session}))
            .await?;
        self.request("session/delete", json!({"sessionId":session}))
            .await?;
        self.inner.state.lock().await.session = None;
        Ok(())
    }

    pub async fn session_id(&self) -> Option<String> {
        self.inner.state.lock().await.session.clone()
    }
    pub async fn config_options(&self) -> Vec<Value> {
        self.inner.state.lock().await.config_options.clone()
    }
    pub async fn commands(&self) -> Vec<Value> {
        self.with_commands(<[Value]>::to_vec).await
    }
    pub(crate) async fn with_commands<T>(&self, read: impl FnOnce(&[Value]) -> T) -> T {
        read(&self.inner.state.lock().await.commands)
    }
    pub async fn modes(&self) -> Value {
        self.inner.state.lock().await.modes.clone()
    }
    pub async fn new_session(&self) -> Result<String> {
        self.inner.permissions.lock().unwrap().clear();
        let result = self
            .request(
                "session/new",
                json!({"cwd":self.inner.options.cwd,"mcpServers":self.inner.mcp_servers}),
            )
            .await?;
        let session = result["sessionId"]
            .as_str()
            .context("ACP did not return a session ID")?
            .to_owned();
        let mut state = self.inner.state.lock().await;
        state.session = Some(session.clone());
        state.config_options = result["configOptions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        state.modes = result["modes"].clone();
        state.commands = state.early_commands.remove(&session).unwrap_or_default();
        state.early_commands.clear();
        Ok(session)
    }
    pub async fn load_session(&self, session: &str, resume: bool) -> Result<Vec<Value>> {
        self.inner.permissions.lock().unwrap().clear();
        {
            let mut history = self.inner.history.lock().unwrap();
            if history.is_some() || self.accepts_followups() {
                bail!("A session operation is already active");
            }
            *history = Some(History::default());
        }
        struct HistoryGuard(Arc<Inner>);
        impl Drop for HistoryGuard {
            fn drop(&mut self) {
                self.0.history.lock().unwrap().take();
            }
        }
        let _guard = HistoryGuard(self.inner.clone());
        let previous = self.session_id().await;
        self.inner.state.lock().await.session = Some(session.into());
        let capabilities = self.inner.state.lock().await.capabilities.clone();
        let method = if resume && !capabilities["sessionCapabilities"]["resume"].is_null() {
            "session/resume"
        } else {
            "session/load"
        };
        let result = self.request(method, json!({"sessionId":session,"cwd":self.inner.options.cwd,"mcpServers":self.inner.mcp_servers})).await;
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                self.inner.state.lock().await.session = previous;
                return Err(error);
            }
        };
        let mut state = self.inner.state.lock().await;
        state.config_options = result["configOptions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        state.modes = result["modes"].clone();
        drop(state);
        let history = self.inner.history.lock().unwrap().take().unwrap();
        if history.overflow {
            bail!("ACP loaded history exceeded limit");
        }
        Ok(history.updates)
    }
    pub async fn list_sessions(&self) -> Result<Vec<Value>> {
        let mut sessions = vec![];
        let mut cursor = Value::Null;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..100 {
            let mut params = json!({});
            if !cursor.is_null() {
                params["cursor"] = cursor.clone();
            }
            let result = self.request("session/list", params).await?;
            sessions.extend(result["sessions"].as_array().into_iter().flatten().cloned());
            cursor = result["nextCursor"].clone();
            if cursor.as_str().unwrap_or("").is_empty() {
                return Ok(sessions);
            }
            if !seen.insert(cursor.to_string()) {
                bail!("ACP list cursor repeated");
            }
        }
        bail!("ACP session list exceeded page limit")
    }

    pub async fn set_mode(&self, mode: &str) -> Result<()> {
        let modes = self.modes().await;
        if !modes["availableModes"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|item| item["id"] == mode)
        {
            bail!("Mode is not advertised");
        }
        self.request(
            "session/set_mode",
            json!({"sessionId":self.session_id().await,"modeId":mode}),
        )
        .await?;
        self.inner.state.lock().await.modes["currentModeId"] = mode.into();
        Ok(())
    }
    pub async fn set_option(&self, id: &str, value: &str) -> Result<Value> {
        let state = self.inner.state.lock().await;
        let option = state
            .config_options
            .iter()
            .find(|item| item["id"] == id)
            .context("ACP does not advertise this configuration option")?;
        if !choice_contains(&option["options"], value) {
            bail!("Value is not advertised for this option");
        }
        drop(state);
        let result = self
            .request(
                "session/set_config_option",
                json!({"sessionId":self.session_id().await,"configId":id,"value":value}),
            )
            .await?;
        let options = result["configOptions"]
            .as_array()
            .context("Configuration switch was not confirmed")?;
        let confirmed = options
            .iter()
            .find(|item| item["id"] == id && item["currentValue"] == value)
            .cloned();
        // The response describes the session even if it didn't apply this value.
        replace_config_options(&mut *self.inner.state.lock().await, options.clone());
        confirmed.context("Configuration switch was not confirmed")
    }
}
