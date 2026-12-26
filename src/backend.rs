pub use crate::acp::{InlineImage, Options, Output, Response};
pub(crate) mod session_defaults;
pub(crate) mod harness_provider;
pub(crate) mod harness_generated;
use anyhow::{Result, bail};
use serde_json::Value;
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, watch};

pub(crate) type CollectedReply = Arc<dyn Fn(&str, Option<&str>) + Send + Sync>;

pub(crate) struct PromptControl {
    cancel: watch::Receiver<bool>,
    dispatched: watch::Sender<bool>,
    collected: CollectedReply,
    pub(crate) goal: Option<crate::goal_status::Active>,
}

#[derive(Debug)]
pub(crate) struct PromptNotDispatched;

impl std::fmt::Display for PromptNotDispatched {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("Prompt cancelled before dispatch")
    }
}
impl std::error::Error for PromptNotDispatched {}

impl PromptControl {
    #[cfg(unix)]
    pub(crate) fn new(
        cancel: watch::Receiver<bool>,
        collected: CollectedReply,
    ) -> (Self, watch::Receiver<bool>) {
        let (dispatched, receipt) = watch::channel(false);
        (
            Self {
                cancel,
                dispatched,
                collected,
                goal: None,
            },
            receipt,
        )
    }

    #[cfg(unix)]
    pub(crate) fn was_dispatched(&self) -> bool {
        *self.dispatched.borrow()
    }

    pub(crate) fn recorder(&self) -> CollectedReply {
        Arc::clone(&self.collected)
    }

    /// Ordering point shared with the cancellation sender. After this point the
    /// transport may have accepted the request; keep collecting its result.
    pub(crate) fn dispatch<T>(control: Option<&Self>, submit: impl FnOnce() -> T) -> Result<T> {
        if let Some(control) = control {
            let cancelled = control.cancel.borrow();
            if *cancelled {
                return Err(PromptNotDispatched.into());
            }
            let result = submit();
            control.dispatched.send_replace(true);
            Ok(result)
        } else {
            Ok(submit())
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Acp,
    OpenCodeNative,
}
impl Transport {
    pub fn select(backend: &str, config: &Value) -> Result<Self> {
        let transport = match config.get("transport") {
            None => "acp",
            Some(value) => value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("Backend transport must be an explicit string"))?,
        };
        match transport {
            "acp" => Ok(Self::Acp),
            "native" if backend == "opencode" => Ok(Self::OpenCodeNative),
            _ => bail!("Unsupported transport for selected backend"),
        }
    }
}

#[derive(Clone)]
pub enum Client {
    Acp(crate::acp::Client),
    Native(crate::native_client::Client),
}
pub(crate) enum PermissionGuard {
    Acp {
        _guard: crate::acp::PermissionGuard,
    },
    Native {
        _guard: crate::native_client::PermissionGuard,
    },
}
macro_rules! dispatch {
    ($self:expr, $method:ident $(, $argument:expr)*) => {
        match $self { Client::Acp(client) => client.$method($($argument),*), Client::Native(client) => client.$method($($argument),*) }
    };
}
macro_rules! dispatch_async {
    ($self:expr, $method:ident $(, $argument:expr)*) => {
        match $self { Client::Acp(client) => client.$method($($argument),*).await, Client::Native(client) => client.$method($($argument),*).await }
    };
}
impl Client {
    pub fn transport_name(&self) -> &'static str {
        match self {
            Self::Acp(_) => "ACP",
            Self::Native(_) => "OpenCode native",
        }
    }
    pub async fn connect(
        transport: Transport,
        options: Options,
        servers: Vec<Value>,
    ) -> Result<Self> {
        Self::connect_scoped(transport, options, servers, false).await
    }

    pub(crate) async fn connect_scoped(
        transport: Transport,
        mut options: Options,
        servers: Vec<Value>,
        goal_status: bool,
    ) -> Result<Self> {
        match transport {
            Transport::Acp => Ok(Self::Acp(
                crate::acp::Client::connect_scoped(options, servers, goal_status).await?,
            )),
            Transport::OpenCodeNative => {
                if options.args == ["acp"] {
                    options.args.clear();
                }
                if options.args.iter().any(|argument| argument == "acp") {
                    bail!("ACP arguments cannot be used for native serve");
                }
                Ok(Self::Native(
                    crate::native_client::Client::connect(options, servers).await?,
                ))
            }
        }
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        dispatch!(self, subscribe)
    }
    pub fn working_directory(&self) -> &std::path::Path {
        dispatch!(self, working_directory)
    }
    pub fn queues_followups(&self) -> bool {
        matches!(self, Self::Acp(client) if client.queues_followups())
    }
    pub fn enable_serial_followups(&self) {
        if let Self::Acp(client) = self {
            client.enable_serial_followups();
        }
    }
    pub fn accepts_followups(&self) -> bool {
        dispatch!(self, accepts_followups)
    }
    pub(crate) fn acp_transport_closed(&self) -> bool {
        matches!(self, Self::Acp(client) if client.transport_closed())
    }
    /// Check the already-bound session without opening, recovering, or modifying it.
    pub(crate) async fn model_session_available(&self, expected: &str) -> bool {
        if expected.is_empty() || self.session_id().await.as_deref() != Some(expected) {
            return false;
        }
        match self {
            Self::Acp(client) => !client.transport_closed(),
            Self::Native(client) => {
                client.refresh_bound_model(expected).await
                    && self.session_id().await.as_deref() == Some(expected)
            }
        }
    }
    pub async fn session_id(&self) -> Option<String> {
        dispatch_async!(self, session_id)
    }
    pub async fn inline_images(&self) -> Vec<InlineImage> {
        dispatch_async!(self, inline_images)
    }
    pub async fn prompt_observation(&self) -> (Output, Option<String>, Value) {
        dispatch_async!(self, prompt_observation)
    }
    pub async fn config_options(&self) -> Vec<Value> {
        dispatch_async!(self, config_options)
    }
    pub async fn modes(&self) -> Value {
        dispatch_async!(self, modes)
    }
    pub async fn commands(&self) -> Vec<Value> {
        dispatch_async!(self, commands)
    }
    #[cfg(unix)]
    pub(crate) async fn with_bound_commands<T: Default>(
        &self,
        expected: &str,
        read: impl FnOnce(&[Value]) -> T,
    ) -> T {
        match self {
            Self::Acp(client) => {
                if client.transport_closed()
                    || client.session_id().await.as_deref() != Some(expected)
                {
                    return T::default();
                }
                client.with_commands(read).await
            }
            Self::Native(client) => client.with_bound_commands(expected, read).await,
        }
    }
    pub async fn new_session(&self) -> Result<String> {
        dispatch_async!(self, new_session)
    }
    pub async fn load_session(&self, session: &str, resume: bool) -> Result<Vec<Value>> {
        dispatch_async!(self, load_session, session, resume)
    }
    pub async fn list_sessions(&self) -> Result<Vec<Value>> {
        dispatch_async!(self, list_sessions)
    }
    pub async fn close_session(&self) -> Result<()> {
        dispatch_async!(self, close_session)
    }
    pub async fn delete_session(&self) -> Result<()> {
        dispatch_async!(self, delete_session)
    }
    pub async fn prompt(&self, text: &str, images: Vec<Value>) -> Result<Response> {
        dispatch_async!(self, prompt, text, images)
    }
    pub(crate) async fn prompt_controlled(
        &self,
        text: &str,
        images: Vec<Value>,
        control: Option<&PromptControl>,
    ) -> Result<Response> {
        dispatch_async!(self, prompt_controlled, text, images, control)
    }
    pub async fn forward(&self, text: &str) -> Result<()> {
        dispatch_async!(self, forward, text)
    }
    pub async fn forward_content(&self, text: &str, images: Vec<Value>) -> Result<()> {
        match self {
            Self::Native(client) => client.forward_content(text, images).await,
            Self::Acp(client) if images.is_empty() => client.forward(text).await,
            Self::Acp(_) => {
                bail!("ACP backend cannot queue image follow-ups; nothing was submitted")
            }
        }
    }
    pub async fn cancel(&self) -> Result<()> {
        dispatch_async!(self, cancel)
    }
    #[cfg(unix)]
    pub(crate) async fn request_workspace_cancellation(&self) -> Result<()> {
        match self {
            Self::Acp(client) => client.request_cancellation().await,
            Self::Native(client) => client.cancel().await,
        }
    }
    #[cfg(unix)]
    pub(crate) async fn retire_workspace_transport(&self) -> Result<()> {
        match self {
            Self::Acp(client) => client.shutdown().await,
            Self::Native(client) => client.retire_workspace_transport().await,
        }
    }
    pub async fn set_mode(&self, mode: &str) -> Result<()> {
        dispatch_async!(self, set_mode, mode)
    }
    pub async fn set_option(&self, id: &str, value: &str) -> Result<Value> {
        dispatch_async!(self, set_option, id, value)
    }
    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        dispatch_async!(self, request, method, params)
    }
    pub async fn shutdown(&self) -> Result<()> {
        dispatch_async!(self, shutdown)
    }
    pub(crate) fn form_handler(
        &self,
    ) -> Option<(
        crate::native_client::FormGuard,
        mpsc::Receiver<crate::native_client::FormRequest>,
    )> {
        match self {
            Self::Native(client) => Some(client.form_handler()),
            Self::Acp(_) => None,
        }
    }
    pub(crate) fn permission_handler(
        &self,
    ) -> (
        mpsc::Receiver<crate::acp::PermissionRequest>,
        PermissionGuard,
    ) {
        match self {
            Self::Acp(client) => {
                let (receiver, guard) = client.permission_handler();
                (receiver, PermissionGuard::Acp { _guard: guard })
            }
            Self::Native(client) => {
                let (receiver, guard) = client.permission_handler();
                (receiver, PermissionGuard::Native { _guard: guard })
            }
        }
    }
    #[cfg(test)]
    pub(crate) fn fail_expiry_shutdown_once(&self) {
        if let Self::Acp(client) = self {
            client.fail_expiry_shutdown_once();
        }
    }
    #[cfg(test)]
    pub(crate) async fn hold_expiry_shutdown(
        &self,
    ) -> tokio::sync::MutexGuard<'_, tokio::process::Child> {
        match self {
            Self::Acp(client) => client.hold_expiry_shutdown().await,
            Self::Native(_) => panic!("ACP-only test hook"),
        }
    }
    #[cfg(test)]
    pub(crate) fn same_expiry_client(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Acp(first), Self::Acp(second)) => first.same_expiry_client(second),
            _ => false,
        }
    }
}
