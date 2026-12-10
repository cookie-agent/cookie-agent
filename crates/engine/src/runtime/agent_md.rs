use cookie_agent_protocol::{
    AgentMdEntry, AgentMdProject, AgentMdSkipped, AgentMdWorkspace, AttachmentName, DiagnosticKind,
    DiagnosticSource, RuntimeAttachment, RuntimeId, SafeDisplayText, SessionId,
};
use cookie_agent_runtime_api::context::{AGENT_MD_MAX_BYTES, AgentMdContext, load_root_agent_md};

use super::{Engine, EngineError, Event};

/// One source of root instructions, in prompt order: daemon user, daemon
/// project, or a coding attachment's workspace.
#[derive(Clone)]
pub(crate) struct AttachmentAgentMd {
    pub(crate) attachment: AttachmentName,
    pub(crate) entries: Vec<AgentMdEntry>,
    pub(crate) skipped: Vec<AgentMdSkipped>,
    pub(crate) project: Option<AgentMdProject>,
    pub(crate) user: bool,
    pub(crate) workspace: Option<AgentMdWorkspace>,
    pub(crate) error: Option<String>,
}

impl AttachmentAgentMd {
    pub(crate) fn records(self, in_place: bool) -> Vec<Event> {
        let mut records = Vec::new();
        let workspace_label = self
            .workspace
            .as_ref()
            .map(|workspace| format!("{} ({})", workspace.machine, workspace.workspace));
        let source = if self.user {
            serde_json::json!({"user": true})
        } else if let Some(project) = &self.project {
            serde_json::json!({"project": project})
        } else {
            serde_json::json!({"workspace": self.workspace})
        };
        if !self.entries.is_empty() {
            records.push(Event::AgentMdLoaded {
                entries: self.entries,
                attachment: self.attachment.clone(),
                project: self.project,
                user: self.user,
                workspace: self.workspace,
                in_place,
            });
        }
        for skip in &self.skipped {
            let mut diagnostic = Event::agent_md_skipped(skip, &self.attachment);
            if let Event::Diagnostic {
                message,
                detail: Some(detail),
                ..
            } = &mut diagnostic
            {
                detail["instruction_source"] = source.clone();
                if let Some(workspace) = &workspace_label {
                    *message = format!("Workspace instructions on {workspace}: {message}");
                }
            }
            records.push(diagnostic);
        }
        if let Some(error) = self.error {
            records.push(Event::Diagnostic {
                source: DiagnosticSource::engine("agent-md").expect("static source"),
                kind: DiagnosticKind::new("agent_md_unreadable").expect("static kind"),
                message: error,
                count: None,
                detail: Some(serde_json::json!({
                    "attachment": self.attachment,
                    "instruction_source": source,
                })),
            });
        }
        records
    }
}

impl Engine {
    async fn daemon_agent_md(
        &self,
        session: SessionId,
        preset: Option<&str>,
    ) -> Vec<AttachmentAgentMd> {
        let mut loaded = Vec::new();
        if let Ok(root) = self.configuration_root() {
            // Selections carry validated agent preset IDs. Never use anything
            // else as a path component, even on internal calls to this helper.
            let preset = preset
                .filter(|name| cookie_agent_protocol::AgentId::new(*name).is_ok())
                .map(str::to_owned);
            let read = tokio::task::spawn_blocking(move || {
                let agents = root.join("agents");
                let read = |directory: &std::path::Path, source: &str| {
                    load_root_agent_md(
                        directory,
                        SafeDisplayText::new(source).expect("bounded user source"),
                        AGENT_MD_MAX_BYTES,
                    )
                };
                if let Some(preset) = preset {
                    let context = read(
                        &agents.join(&preset),
                        &format!("daemon-user:agents/{preset}/AGENTS.md"),
                    )?;
                    if !context.entries.is_empty() || !context.skipped.is_empty() {
                        return Ok(context);
                    }
                }
                read(&agents, "daemon-user:agents/AGENTS.md")
            })
            .await;
            let (context, error) = match read {
                Ok(Ok(context)) => (context, None),
                Ok(Err(error)) => (
                    AgentMdContext::default(),
                    Some(format!("Daemon user instructions: {error}")),
                ),
                Err(error) => (
                    AgentMdContext::default(),
                    Some(format!("Daemon user instructions lookup failed: {error}")),
                ),
            };
            loaded.push(AttachmentAgentMd {
                attachment: AttachmentName::new(RuntimeId::GLOBAL).expect("static attachment"),
                entries: context.entries,
                skipped: context.skipped,
                project: None,
                user: true,
                workspace: None,
                error,
            });
        }
        loaded.extend(self.project_agent_md(session).await);
        loaded
    }

    pub(super) fn workspace_agent_md_source(
        &self,
        attachment: &RuntimeAttachment,
    ) -> Option<AgentMdWorkspace> {
        let workspace = attachment.workspace.clone()?;
        Some(AgentMdWorkspace {
            machine: self
                .runtime_machine(attachment.runtime_id.as_str())
                .map_or_else(
                    || format!("runtime:{}", attachment.runtime_id),
                    |machine| machine.to_string(),
                ),
            workspace,
        })
    }

    /// `None` means the workspace runtime is away, not a successful empty
    /// lookup. An RPC/read error also keeps the previous context at a
    /// checkpoint, but is diagnosed separately from an absent runtime.
    pub(super) async fn workspace_agent_md(
        &self,
        session: SessionId,
        attachment: &RuntimeAttachment,
        preset: Option<&str>,
    ) -> Option<AttachmentAgentMd> {
        let workspace = self.workspace_agent_md_source(attachment)?;
        let instance = self
            .inner
            .runtimes
            .instance(self.root_session_of(session), attachment)?;
        let (context, error) = match instance.root_agent_md(&workspace.workspace, preset).await {
            Ok(Some(context)) => (context, None),
            Ok(None) => return None,
            Err(error) => (
                AgentMdContext::default(),
                Some(format!(
                    "Workspace instructions on {} ({}): {error}",
                    workspace.machine, workspace.workspace
                )),
            ),
        };
        Some(AttachmentAgentMd {
            attachment: attachment.name.clone(),
            entries: context.entries,
            skipped: context.skipped,
            project: None,
            user: false,
            workspace: Some(workspace),
            error,
        })
    }

    /// Fresh native root context, also used by checkpoints. `current` is
    /// the visible workspace context a checkpoint may keep if it cannot
    /// re-read the same machine/workspace. Old workspace presets never
    /// become daemon user instructions.
    pub(crate) async fn load_agent_md(
        &self,
        session: SessionId,
        preset: Option<&str>,
        agent_override: Option<bool>,
    ) -> Result<Vec<AttachmentAgentMd>, EngineError> {
        self.checkpoint_agent_md(session, preset, agent_override, &[])
            .await
    }

    pub(crate) async fn checkpoint_agent_md(
        &self,
        session: SessionId,
        preset: Option<&str>,
        agent_override: Option<bool>,
        current: &[AttachmentAgentMd],
    ) -> Result<Vec<AttachmentAgentMd>, EngineError> {
        if !agent_override.unwrap_or(self.inner.config.load().runtime.agent_md.enabled) {
            return Ok(Vec::new());
        }
        let mut loaded = self.daemon_agent_md(session, preset).await;
        for attachment in self.session_runtimes(session)? {
            let Some(source) = self.workspace_agent_md_source(&attachment) else {
                continue;
            };
            let read = self.workspace_agent_md(session, &attachment, preset).await;
            let previous = if read.as_ref().is_none_or(|result| result.error.is_some()) {
                current.iter().find(|kept| {
                    kept.workspace.as_ref() == Some(&source) && kept.attachment == attachment.name
                })
            } else {
                None
            };
            match (read, previous) {
                (Some(mut read), previous) => {
                    if let Some(previous) = previous {
                        read.entries.clone_from(&previous.entries);
                    }
                    loaded.push(read);
                }
                (None, Some(previous)) => loaded.push(AttachmentAgentMd {
                    skipped: Vec::new(),
                    error: None,
                    ..previous.clone()
                }),
                (None, None) => {}
            }
        }
        loaded.retain(|result| {
            !result.entries.is_empty() || !result.skipped.is_empty() || result.error.is_some()
        });
        Ok(loaded)
    }
}
