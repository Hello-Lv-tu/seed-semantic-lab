use crate::agent::{Agent, AgentHandle, Command, SpawnOptions};
use crate::attachment::AttachmentStore;
use crate::config::{Config, ModelProfile};
use crate::events::AgentInfo;
use crate::session::SessionStore;
use anyhow::{Context, Result, anyhow};
use std::path::PathBuf;
use std::sync::Arc;

pub struct AgentRegistry {
    pub store: Arc<SessionStore>,
    pub attachments: Arc<AttachmentStore>,
    pub config: Arc<Config>,
    handles: std::collections::BTreeMap<String, AgentHandle>,
}

impl AgentRegistry {
    pub fn new(
        store: Arc<SessionStore>,
        attachments: Arc<AttachmentStore>,
        config: Arc<Config>,
    ) -> Self {
        Self {
            store,
            attachments,
            config,
            handles: std::collections::BTreeMap::new(),
        }
    }

    pub fn profile(&self, name: Option<&str>) -> Result<ModelProfile> {
        match name {
            Some(name) => self.config.model(name).cloned(),
            None => self.config.default_model().cloned(),
        }
    }

    pub async fn spawn_new(
        &mut self,
        cwd: PathBuf,
        profile_name: Option<&str>,
        title: Option<String>,
    ) -> Result<AgentHandle> {
        let profile = self.profile(profile_name)?;
        let handle = Agent::spawn(SpawnOptions {
            cwd,
            profile,
            session: None,
            title,
            kind: "main".to_string(),
            observer_session: None,
            config: self.config.clone(),
            store: self.store.clone(),
            attachments: self.attachments.clone(),
        })
        .await?;
        self.handles.insert(handle.id.clone(), handle.clone());
        Ok(handle)
    }

    pub async fn resume(&mut self, session_id: &str) -> Result<AgentHandle> {
        if let Some(handle) = self.handles.values().find(|h| h.session_id == session_id) {
            return Ok(handle.clone());
        }
        let session = self
            .store
            .get_session(session_id)
            .await?
            .with_context(|| format!("找不到会话: {session_id}"))?;
        let profile = self
            .config
            .model(&session.profile)
            .cloned()
            .with_context(|| format!("会话使用的模型配置 `{}` 已不存在", session.profile))?;
        let handle = Agent::spawn(SpawnOptions {
            cwd: PathBuf::from(&session.cwd),
            profile,
            session: Some(session),
            title: None,
            kind: "main".to_string(),
            observer_session: None,
            config: self.config.clone(),
            store: self.store.clone(),
            attachments: self.attachments.clone(),
        })
        .await?;
        self.handles.insert(handle.id.clone(), handle.clone());
        Ok(handle)
    }

    pub async fn spawn_duplex(
        &mut self,
        target_session: &str,
        profile_name: Option<&str>,
    ) -> Result<AgentHandle> {
        let target = self
            .store
            .get_session(target_session)
            .await?
            .with_context(|| format!("找不到观察目标会话: {target_session}"))?;
        let profile_name = profile_name.unwrap_or(&target.profile);
        let profile = self.profile(Some(profile_name))?;
        let handle = Agent::spawn(SpawnOptions {
            cwd: PathBuf::from(&target.cwd),
            profile,
            session: None,
            title: Some(format!("全双工 · {}", target.title)),
            kind: "duplex".to_string(),
            observer_session: Some(target.id.clone()),
            config: self.config.clone(),
            store: self.store.clone(),
            attachments: self.attachments.clone(),
        })
        .await?;
        self.handles.insert(handle.id.clone(), handle.clone());
        Ok(handle)
    }

    pub fn get(&self, id_or_session: &str) -> Option<AgentHandle> {
        self.handles.get(id_or_session).cloned().or_else(|| {
            self.handles
                .values()
                .find(|handle| handle.session_id == id_or_session)
                .cloned()
        })
    }

    pub fn handles(&self) -> Vec<AgentHandle> {
        self.handles.values().cloned().collect()
    }

    pub fn last_main(&self) -> Option<AgentHandle> {
        self.handles
            .values()
            .rev()
            .find(|handle| handle.kind == "main")
            .cloned()
    }

    pub async fn infos(&self) -> Result<Vec<AgentInfo>> {
        let mut infos = Vec::new();
        for handle in self.handles.values() {
            let Some(session) = self.store.get_session(&handle.session_id).await? else {
                continue;
            };
            infos.push(AgentInfo {
                agent_id: handle.id.clone(),
                session_id: handle.session_id.clone(),
                title: session.title,
                profile: handle.profile.clone(),
                status: handle.status(),
                kind: session.kind,
                created_at: session.created_at,
            });
        }
        infos.sort_by_key(|info| info.created_at);
        Ok(infos)
    }

    pub async fn stop(&mut self, id_or_session: &str) -> Result<()> {
        let handle = self
            .get(id_or_session)
            .with_context(|| format!("找不到 Agent: {id_or_session}"))?;
        handle
            .send(Command::Shutdown)
            .await
            .map_err(|error| anyhow!("{error}"))
    }

    pub async fn stop_all(&mut self) {
        for handle in self.handles.values() {
            let _ = handle.send(Command::Shutdown).await;
        }
    }
}
