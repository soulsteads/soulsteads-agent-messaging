//! One explicitly enrolled peer network for private Workspace direct chats.
use super::{Bridge, OwnerRegistry};
use crate::{
    delivery::{AdmissionConfig, AgentId},
    gateway::Agent,
    workspace::{NetworkConfig, NetworkPeer},
};
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak},
};

pub struct GatewayNetwork {
    pub(super) registry: Arc<OwnerRegistry>,
    peers: BTreeMap<String, NetworkPeer>,
    targets: Mutex<BTreeMap<String, Weak<Bridge>>>,
}

impl GatewayNetwork {
    pub fn build(config: &NetworkConfig, agents: &[Agent]) -> Result<Option<Arc<Self>>> {
        if !config.enabled {
            return Ok(None);
        }
        let records = config.peers.iter().map(|peer| json!({
            "id":peer.agent, "name":peer.agent, "allowedSenders":peer.allowed_senders,
            "target":{"platform":"workspace","context":peer.conversation.to_string(),"backend":peer.backend},
        })).collect::<Vec<_>>();
        let admission = AdmissionConfig::from_value(
            &json!({"agentMessaging":{"enabled":true,"agents":records}}),
        )?
        .context("Missing Agent Network policy")?;
        let mut stores = BTreeMap::new();
        let mut peers = BTreeMap::new();
        for peer in &config.peers {
            let agent = agents
                .iter()
                .find(|agent| agent.id == peer.agent)
                .context("Missing Agent Network peer")?;
            let id = AgentId::try_from(peer.agent.as_str())?;
            let default = agent.config["acp"]["defaultBackend"]
                .as_str()
                .context("Missing peer backend")?;
            stores.insert(id, (agent.state.join("sessions.json"), default.into()));
            peers.insert(peer.agent.clone(), peer.clone());
        }
        Ok(Some(Arc::new(Self {
            registry: OwnerRegistry::new_scoped(admission, stores)?,
            peers,
            targets: Mutex::default(),
        })))
    }

    pub fn enroll(self: &Arc<Self>, id: &str, bridge: &mut Bridge) -> Result<()> {
        let Some(peer) = self.peers.get(id) else {
            return Ok(());
        };
        ensure!(
            bridge.owner_registry.is_none(),
            "Workspace bridge already has an owner registry"
        );
        ensure!(
            bridge.selected("workspace", &peer.conversation.to_string())? == peer.backend
                && bridge.has_persisted("workspace", &peer.conversation.to_string())?,
            "Workspace peer backend changed"
        );
        #[cfg(unix)]
        {
            let execution = bridge.workspace_execution(Some(peer.conversation), None, None)?;
            ensure!(
                execution.home_link.is_none()
                    && execution.backend == peer.backend
                    && execution.transport == crate::backend::Transport::Acp
                    && matches!(execution.binding, crate::runtime::WorkspaceBinding::Saved),
                "Workspace peer is not an attached configured ACP session"
            );
        }
        let agent = AgentId::try_from(id)?;
        ensure!(
            self.registry.owns_store(&agent, &bridge.store.0),
            "Workspace peer store does not match enrollment"
        );
        bridge.owner_registry = Some(self.registry.clone());
        bridge.gateway_peer = Some((self.clone(), peer.clone()));
        Ok(())
    }

    pub fn register(&self, id: &str, bridge: &Arc<Bridge>) -> Result<()> {
        if !self.peers.contains_key(id) {
            return Ok(());
        }
        let Some((network, peer)) = &bridge.gateway_peer else {
            anyhow::bail!("Workspace peer is not enrolled");
        };
        ensure!(
            std::ptr::eq(self, Arc::as_ptr(network)) && peer.agent == id,
            "Workspace peer scope mismatch"
        );
        #[cfg(unix)]
        bridge.check_workspace_state()?;
        self.registry
            .bind_store(AgentId::try_from(id)?, &bridge.store)?;
        let mut targets = self
            .targets
            .lock()
            .map_err(|_| anyhow::anyhow!("Agent Network is unavailable"))?;
        ensure!(
            !targets.contains_key(id),
            "Workspace peer already registered"
        );
        targets.insert(id.into(), Arc::downgrade(bridge));
        Ok(())
    }

    pub(super) fn target(&self, id: &str) -> Option<Arc<Bridge>> {
        self.targets.lock().ok()?.get(id)?.upgrade()
    }
}
