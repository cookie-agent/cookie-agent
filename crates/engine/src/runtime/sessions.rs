pub(super) mod delete;
pub(super) mod history;
pub(super) mod pins;
pub(super) mod residency;
pub(super) mod unread;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use cookie_agent_protocol::{
    AgentId, ChildSummary, EventOrigin, InvocationId, PermissionMode, PermissionRule, RunSelection,
    SessionForkResult, SessionId, SessionMeta, SessionOrigin, SessionPermissionOverlay,
    SessionRenameChange, SessionRenameParams, SessionRenameResult, SessionRevertResult,
    SessionStatus, SessionTitleChange, SessionUsageResult, UsageRollup,
};

use super::{
    Engine, EngineError, Event, SessionCommand,
    delegation::DELEGATION_RECOVERY_SETTLE_BOUND,
    helpers::{root_id, session_cwd_identity, session_depth},
};
use crate::policy::{self, freeze_root_agent_policy, resolve_agent};
use crate::session::SessionError;

/// What made a root session: a cron job's fire or a webhook's event,
/// recorded with its creation, and the title it starts with: none leaves it
/// to the automatic title (`title_auto`).
pub(crate) struct SessionCreator {
    pub(crate) by: CreatedBy,
    pub(crate) title: Option<cookie_agent_protocol::SessionTitle>,
}

/// The title a cron job's or a webhook's new session starts with: the
/// template's `title`, else the owner's label, then ` · ` and the thread key
/// or the local time (`docs/site/specs/webhooks-view.md` section 6). None
/// when `title_auto` asks for the automatic title and it is generated.
pub(crate) fn run_session_title(
    template: &crate::crons::StoredTemplate,
    label: impl FnOnce() -> String,
    suffix: &str,
    generated: bool,
) -> Result<Option<cookie_agent_protocol::SessionTitle>, String> {
    if template.title_auto && generated {
        return Ok(None);
    }
    let mut name = template.title.clone().unwrap_or_else(label);
    // Room for the separator and the suffix within the title limit.
    let room = cookie_agent_protocol::SessionTitle::MAX_BYTES.saturating_sub(suffix.len() + 8);
    while name.len() > room {
        name.pop();
    }
    cookie_agent_protocol::SessionTitle::new(format!("{name} · {suffix}"))
        .map(Some)
        .map_err(|error| error.to_string())
}

/// Whose fire or event created a session.
pub(crate) enum CreatedBy {
    Cron(cookie_agent_protocol::SessionCron),
    Webhook(cookie_agent_protocol::SessionWebhook),
}

impl Engine {
    /// The accepted selection, advanced only by a committed fallback model turn.
    pub fn session_model_selection(&self, session: SessionId) -> Result<RunSelection, EngineError> {
        let projection = self.inner.store.get(session)?;
        Ok(projection
            .log
            .state()
            .model()
            .selection
            .clone()
            .unwrap_or_else(|| projection.meta.creation_selection.clone()))
    }
    /// Rebuilds the visible grant set from the grant sets cached by loaded
    /// trees (root logs included), so it never reads a log (tree-local C4).
    pub(super) fn rebuild_visible_tree_grants(&self) {
        let invalidated = self.inner.grant_journals.invalidated_ids();
        let grants = self
            .inner
            .store
            .loaded_tree_grants()
            .into_iter()
            .filter(|grant| !invalidated.contains(&grant.grant_id))
            .collect::<Vec<_>>();
        self.inner.approvals.store.replace(grants);
    }

    /// The current runtime and the root policy a session created with
    /// `selection` would freeze. The caller reconciles the provider store
    /// first.
    pub(crate) fn freeze_selection_policy(
        &self,
        selection: &RunSelection,
    ) -> Result<
        (
            Arc<crate::runtime_snapshot::PublishedRuntime>,
            policy::FrozenRunPolicy,
        ),
        EngineError,
    > {
        let runtime = self.current_runtime();
        let agents = runtime.agents_for_preset(selection.preset.as_deref())?;
        let acp = agents
            .get(&selection.agent)
            .is_some_and(|agent| agent.acp.is_some());
        if !acp && runtime.result.snapshot.models.is_empty() {
            return Err(EngineError::NoRunnableModel);
        }
        let agent = resolve_agent(&agents, &selection.agent)?.clone();
        // An ACP agent names no model (`docs/site/specs/acp-agents.md`
        // section 4); one no runtime can run now is refused at once.
        if agent.acp.is_some() {
            if !agent.document.frontmatter.enabled
                || !matches!(
                    agent.document.frontmatter.mode,
                    cookie_agent_config::AgentMode::Primary | cookie_agent_config::AgentMode::All
                )
            {
                return Err(EngineError::DisabledAgent(agent.document.id.clone()));
            }
            let (policy, _) = policy::freeze_acp_agent_policy(
                &agent,
                agents,
                Arc::clone(&runtime),
                self.inner.config.load().runtime.delegation.max_depth,
                false,
                policy::ResultLimits::from_config(&self.inner.config.load().runtime),
                self.inner.config.load().runtime.model_retry,
                &crate::permissions::MemoryVariables::default(),
            )?;
            return Ok((runtime, policy));
        }
        let policy = freeze_root_agent_policy(
            &agent,
            agents,
            Arc::clone(&runtime),
            &selection.model,
            self.inner.config.load().runtime.delegation.max_depth,
            policy::ResultLimits::from_config(&self.inner.config.load().runtime),
            self.inner.config.load().runtime.model_retry,
            // A session that does not exist yet has no machine or project.
            &crate::permissions::MemoryVariables::default(),
        )?;
        Ok((runtime, policy))
    }

    /// [`Self::create_session`] that also commits an initial permission
    /// overlay and sets the new tree's permission mode before the session
    /// can run anything. The rules are validated before the session exists.
    ///
    /// `runtimes` names the runtimes the session attaches; instances that
    /// are not running are started first, and a failure creates nothing.
    pub async fn create_session_with_permissions(
        &self,
        selection: RunSelection,
        mode: Option<PermissionMode>,
        rules: Vec<PermissionRule>,
        runtimes: super::attachments::SessionRuntimes,
    ) -> Result<SessionMeta, EngineError> {
        self.create_session_in_project(selection, mode, rules, runtimes, None)
            .await
    }

    /// [`Self::create_session_with_permissions`] for a session that belongs
    /// to `project` (`docs/site/specs/projects.md` section 4): an unknown
    /// project is refused before anything is attached, the creation
    /// records `session_project_set`, and when `runtimes` names no runtimes
    /// the session attaches the project's default `global` and `runtimes`,
    /// if its defaults set them.
    pub async fn create_session_in_project(
        &self,
        selection: RunSelection,
        mode: Option<PermissionMode>,
        rules: Vec<PermissionRule>,
        runtimes: super::attachments::SessionRuntimes,
        project: Option<cookie_agent_protocol::ProjectId>,
    ) -> Result<SessionMeta, EngineError> {
        self.create_root_session(selection, mode, rules, runtimes, project, None, None)
            .await
    }

    /// [`Self::create_session_in_project`] for a session a cron job's fire
    /// creates when `cron` names the job and the session's title: its
    /// creation records the job (`SessionMeta::cron`) and the title. With
    /// `exposure`, the session's tool group and skill choices; without, a
    /// project's defaults' (`docs/site/specs/session-tool-groups.md`
    /// section 5.4).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_root_session(
        &self,
        selection: RunSelection,
        mode: Option<PermissionMode>,
        rules: Vec<PermissionRule>,
        mut runtimes: super::attachments::SessionRuntimes,
        project: Option<cookie_agent_protocol::ProjectId>,
        creator: Option<SessionCreator>,
        exposure: Option<cookie_agent_protocol::ToolExposure>,
    ) -> Result<SessionMeta, EngineError> {
        crate::permissions::check_rule_selectors(&rules).map_err(EngineError::Permission)?;
        let overlay = SessionPermissionOverlay {
            rules,
            ..Default::default()
        };
        overlay
            .validate()
            .map_err(|error| EngineError::Permission(error.to_string()))?;
        if let Some(exposure) = &exposure {
            exposure
                .validate_exact()
                .map_err(|error| EngineError::ToolExposure(error.to_string()))?;
        }
        let mut exposure = exposure;
        if let Some(project) = &project {
            if exposure.is_none() {
                exposure = self
                    .project_exposure_defaults(project)
                    .await?
                    .map(crate::exposure::from_project);
            }
            let defaults = self.project_attachment_defaults(project).await?;
            if runtimes.runtimes.is_none()
                && let Some(defaults) = defaults
            {
                runtimes.global = defaults.global;
                runtimes.runtimes = Some(
                    defaults
                        .runtimes
                        .into_iter()
                        .map(|runtime| super::attachments::SessionRuntimeRequest {
                            runtime_id: runtime.runtime_id.into_string(),
                            capability: runtime
                                .capability
                                .map(cookie_agent_protocol::CapabilityName::into_string),
                            workspace: runtime.workspace.map(std::path::PathBuf::from),
                        })
                        .collect(),
                );
            }
        }
        let acp = self
            .selected_acp_offers(&selection.agent, selection.preset.as_deref())
            .map(|offers| (offers, selection.acp_runtime.clone()));
        // Chosen first: a per-session runtime the session attaches starts
        // for it (`docs/site/specs/temporary-runtimes.md`).
        let id = SessionId::new_v7();
        let attachments = self.resolve_session_runtimes(id, &runtimes, acp).await?;
        let cwd = runtimes
            .cwd
            .as_deref()
            .unwrap_or_else(|| self.inner.store.cwd());
        self.reconcile_provider_store_off_worker().await?;
        let meta = self.create_session_in(id, selection, &attachments, cwd, project, creator)?;
        let session_id = meta.session_id;
        self.connect_session(session_id).await;
        if !overlay.rules.is_empty() {
            self.append(
                session_id,
                None,
                EventOrigin::new("user").expect("static event origin is valid"),
                Event::SessionPermissionOverlaySet { overlay },
            )
            .await?;
        }
        if let Some(exposure) = exposure.filter(|exposure| !exposure.is_empty()) {
            self.append(
                session_id,
                None,
                EventOrigin::new("user").expect("static event origin is valid"),
                Event::SessionToolExposureSet { exposure },
            )
            .await?;
        }
        // A tree without a record is in the protocol's default mode, so
        // `[approval] default_mode` is recorded only when it differs: the
        // tree keeps the mode it started in when the configuration changes.
        let mode = mode.or_else(|| {
            Some(self.default_permission_mode()).filter(|mode| *mode != PermissionMode::default())
        });
        if let Some(mode) = mode {
            // A new tree has no other client to tell: its mode arrives with
            // the session through `session.permission.get`.
            self.store_permission_mode(
                session_id,
                mode,
                EventOrigin::new("user").expect("static event origin is valid"),
            )
            .await?;
        }
        Ok(meta)
    }

    /// Creates a root session attached to `global` and `local`.
    pub fn create_session(&self, selection: RunSelection) -> Result<SessionMeta, EngineError> {
        self.create_session_attached(selection, &self.default_attachments())
    }

    /// Creates a root session whose creation also records `attachments`.
    pub(crate) fn create_session_attached(
        &self,
        selection: RunSelection,
        attachments: &[cookie_agent_protocol::RuntimeAttachment],
    ) -> Result<SessionMeta, EngineError> {
        self.reconcile_provider_store()?;
        self.create_session_in(
            SessionId::new_v7(),
            selection,
            attachments,
            self.inner.store.cwd(),
            None,
            None,
        )
    }

    /// Creates a root session of the client directory `cwd` whose creation
    /// also records `attachments`, which are open. Its `cwd_identity` is the
    /// first workspace among them, else `cwd` ([`session_cwd_identity`]).
    /// A session in `project` records it with its creation.
    fn create_session_in(
        &self,
        id: SessionId,
        selection: RunSelection,
        attachments: &[cookie_agent_protocol::RuntimeAttachment],
        cwd: &std::path::Path,
        project: Option<cookie_agent_protocol::ProjectId>,
        creator: Option<SessionCreator>,
    ) -> Result<SessionMeta, EngineError> {
        let (runtime, policy) = self.freeze_selection_policy(&selection)?;
        // An ACP agent runs on the runtime chosen for it, else the first
        // attached that offers it.
        if let Some(offers) = policy.acp_agent() {
            let mut attached = Vec::new();
            for attachment in attachments {
                if !attached.contains(&attachment.runtime_id) {
                    attached.push(attachment.runtime_id.clone());
                }
            }
            offers
                .place(&attached, None, selection.acp_runtime.as_ref())
                .map_err(EngineError::Acp)?;
        }
        let (cron, webhook, title) = match creator {
            Some(SessionCreator {
                by: CreatedBy::Cron(cron),
                title,
            }) => (Some(cron), None, title),
            Some(SessionCreator {
                by: CreatedBy::Webhook(webhook),
                title,
            }) => (None, Some(webhook), title),
            None => (None, None, None),
        };
        let rename_id = cron
            .as_ref()
            .map(|cron| format!("cron:{}:{}", cron.job_id, cron.fired_at))
            .or_else(|| {
                webhook
                    .as_ref()
                    .map(|webhook| format!("webhook:{}:{}", webhook.webhook_id, webhook.event_id))
            });
        let cwd_identity = session_cwd_identity(attachments, cwd)?;
        // A new root begins an empty tree, so its first handle is trivially
        // unique; it still goes through the same generation path so every
        // session carries a handle uniformly.
        let short_id = super::delegation::handles::generate_handle(
            selection.agent.as_str(),
            &HashSet::new(),
            super::delegation::handles::random_hex,
        )?;
        let creation = Event::SessionCreated {
            cron: cron.clone(),
            webhook,
            history_format: cookie_agent_protocol::HISTORY_FORMAT,
            origin: SessionOrigin::Root,
            short_id,
            cwd_identity: cwd_identity.clone(),
            creation_selection: selection.clone(),
            creation_agent: Box::new(policy.agent.clone()),
            revisions: crate::policy::runtime_revisions(
                &runtime,
                runtime.current_manifest.revision.clone(),
            ),
        };
        let mut initial = super::attachments::initial_attachment_events(attachments);
        if let Some(project) = project {
            initial.push(Event::SessionProjectSet {
                project: Some(project),
            });
        }
        // A run session's title is set with its creation, runless, as a
        // rename is, so no automatic title replaces it.
        if let (Some(title), Some(rename_id)) = (title, rename_id) {
            initial.push(Event::SessionTitleCommitted {
                change: cookie_agent_protocol::SessionTitleChange::UserSet {
                    title,
                    client_rename_id: cookie_agent_protocol::ClientRenameId::new(rename_id)
                        .map_err(|error| EngineError::ToolFailed(error.to_string()))?,
                },
                input_through_seq: 0,
            });
        }
        self.inner.store.create_with_initial(
            id,
            EventOrigin::new("user").expect("static event origin is valid"),
            creation,
            initial,
        )?;
        self.spawn_actor(id)?;
        Ok(self.inner.store.get(id)?.metadata())
    }

    /// Top-level session listing: delegation roots only. Delegated children are
    /// selected through their root's tree and stay reachable via
    /// [`Engine::get_session`], [`Engine::children`], [`Engine::tree`] and
    /// resume.
    ///
    /// A session whose project no longer exists lists as having none.
    #[must_use]
    pub fn list_sessions(&self) -> Vec<SessionMeta> {
        self.list_sessions_in(crate::session::ListWindow::default())
            .0
    }

    /// [`Self::list_sessions`] for the roots last active within `window`,
    /// with every unread, pinned, or busy root whatever its age, and the
    /// cursor of the next older page (`session.list`'s `active_since` and
    /// `before`). A root a cron job will wake counts as busy.
    #[must_use]
    pub fn list_sessions_in(
        &self,
        window: crate::session::ListWindow,
    ) -> (Vec<SessionMeta>, Option<jiff::Timestamp>) {
        let known = self.project_ids();
        let busy = if window == crate::session::ListWindow::default() {
            std::collections::HashSet::new()
        } else {
            let mut busy = self.busy_roots();
            // Placement names the root, even for a cold delegated target. Asking for
            // its parent instead would load the entire tree to list one sidebar row.
            busy.extend(
                self.inner
                    .crons
                    .waiting_targets()
                    .into_iter()
                    .filter_map(|session| self.inner.store.root_of(session).ok()),
            );
            busy
        };
        let list = self.inner.store.list_roots_in(window, &busy);
        let sessions = list
            .sessions
            .into_iter()
            .filter(|meta| matches!(meta.origin, SessionOrigin::Root))
            .map(|meta| self.client_session_meta(meta, |project| known.contains(project)))
            .collect();
        (sessions, list.older)
    }
    pub fn get_session(&self, id: SessionId) -> Result<SessionMeta, EngineError> {
        let session = self.inner.store.get(id)?;
        #[cfg(test)]
        let hook = self
            .inner
            .test_hooks
            .read_only_reopen_hook
            .lock()
            .expect("read-only reopen hook lock poisoned")
            .take();
        #[cfg(test)]
        if let Some(hook) = hook {
            if let Some(reached) = hook
                .reached
                .lock()
                .expect("read-only reopen reached lock poisoned")
                .take()
            {
                let _ = reached.send(());
            }
            let _ = hook
                .release
                .lock()
                .expect("read-only reopen release lock poisoned")
                .recv();
        }
        // A delegated session shows its root's project.
        Ok(self.client_session_meta(session.metadata(), |project| self.project_exists(project)))
    }

    /// What [`Self::get_session`] answers, for a reader that only wants to
    /// show it: a settled session stays out of memory, its log unread.
    pub fn session_meta(&self, id: SessionId) -> Result<SessionMeta, EngineError> {
        let meta = self.inner.store.meta(id)?;
        Ok(self.client_session_meta(meta, |project| self.project_exists(project)))
    }

    pub fn session_usage(&self, id: SessionId) -> Result<SessionUsageResult, EngineError> {
        Ok(self.inner.store.session_usage(id)?)
    }
    pub fn session_tree_usage(&self, id: SessionId) -> Result<SessionUsageResult, EngineError> {
        // A cold root's index is only a cache. Complete the tree before using
        // its summaries, otherwise a missing or stale index can produce a
        // plausible but incomplete rollup.
        self.inner.store.ensure_tree_for(id)?;
        let summaries = self.inner.store.tree_summaries(id)?;
        let mut children: HashMap<SessionId, Vec<(SessionId, InvocationId)>> = HashMap::new();
        let mut rollups = HashMap::new();
        for summary in summaries {
            let session_id = summary.meta.session_id;
            if let SessionOrigin::Delegated {
                root_session_id,
                parent_session_id,
                invocation_id,
                ..
            } = summary.meta.origin
                && root_session_id == id
            {
                let edge = (session_id, invocation_id);
                children.entry(parent_session_id).or_default().push(edge);
            }
            rollups.insert(session_id, summary.usage_rollup);
        }

        let mut usage = UsageRollup::default();
        let session_count = merge_session_tree_usage(id, &children, &rollups, &mut usage)?;
        Ok(SessionUsageResult {
            session: id,
            usage: crate::usage::with_pricing(usage),
            session_count: Some(session_count),
        })
    }
    pub fn delegate_targets(&self, id: SessionId) -> Result<Vec<AgentId>, EngineError> {
        let session = self.inner.store.get(id)?;
        let active = self
            .inner
            .sessions
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .find(|active| active.session == id)
            .cloned();
        let Some(active) = active else {
            return Ok(Vec::new());
        };
        let depth = session_depth(&session.meta.origin);
        Ok(active.policy.delegate_targets(depth))
    }

    /// Why the run in progress of session `id` may not delegate to
    /// `target`, which is not one of its targets.
    pub fn delegate_refusal(&self, id: SessionId, target: &AgentId) -> String {
        self.inner
            .sessions
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .find(|active| active.session == id)
            .map_or_else(
                || "delegate target is not allowed".to_owned(),
                |active| active.policy.delegate_refusal(target),
            )
    }
    pub fn children(
        &self,
        id: SessionId,
    ) -> Result<Vec<cookie_agent_protocol::ChildSummary>, EngineError> {
        // Listing is a use of the tree: complete it first so nested delegations
        // and their summaries are in view (§3.2.2). An incomplete tree is
        // reported, never papered over with the pre-load cache (review L14).
        self.ensure_tree_loaded(id)?;
        let known = self.delegation_membership();
        Ok(self
            .inner
            .store
            .tree_summaries(id)?
            .into_iter()
            .filter(|child| {
                matches!(child.meta.origin, SessionOrigin::Delegated { parent_session_id, .. }
                    if parent_session_id == id)
                    && self.visible_tree_child(&child.meta, &known)
            })
            .map(|child| ChildSummary {
                session_id: child.meta.session_id,
                agent: child.meta.creation_selection.agent.clone(),
                title: child.meta.title.clone(),
                title_updated_seq: child.meta.title_updated_seq,
                status: child.meta.status,
                usage: child.usage,
            })
            .collect())
    }

    fn delegation_membership(&self) -> HashSet<(InvocationId, SessionId, SessionId)> {
        self.inner
            .delegation_events
            .entries()
            .into_iter()
            .map(|entry| {
                (
                    entry.reservation.invocation_id,
                    entry.reservation.parent_session_id,
                    entry.reservation.child_session_id,
                )
            })
            .collect()
    }

    fn visible_tree_child(
        &self,
        meta: &SessionMeta,
        known: &HashSet<(InvocationId, SessionId, SessionId)>,
    ) -> bool {
        matches!(meta.origin, SessionOrigin::Delegated { parent_session_id, invocation_id, .. }
            if known.contains(&(invocation_id, parent_session_id, meta.session_id))
                || self.is_acp_subagent_session(meta.session_id))
    }

    /// Whether `session` is an ACP agent's own subagent, a child no
    /// delegation of cookie's made.
    fn is_acp_subagent_session(&self, session: SessionId) -> bool {
        self.inner
            .store
            .get(session)
            .is_ok_and(|child| child.log.is_acp_subagent())
    }

    /// A client-facing tree snapshot, not a request to load or adopt its root.
    pub fn browse_tree(
        &self,
        id: SessionId,
    ) -> Result<cookie_agent_protocol::SessionTree, EngineError> {
        Ok(self.inner.store.browse_tree(id)?)
    }

    pub fn tree(&self, id: SessionId) -> Result<cookie_agent_protocol::SessionTree, EngineError> {
        self.ensure_tree_loaded(id)?;
        let known = self.delegation_membership();
        let mut metadata = HashMap::new();
        let mut children: HashMap<SessionId, Vec<SessionId>> = HashMap::new();
        for summary in self.inner.store.tree_summaries(id)? {
            let meta = summary.meta;
            if let SessionOrigin::Delegated {
                parent_session_id, ..
            } = meta.origin
            {
                children
                    .entry(parent_session_id)
                    .or_default()
                    .push(meta.session_id);
            }
            metadata.insert(meta.session_id, meta);
        }
        self.tree_summary(id, &mut metadata, &children, &known)
    }

    fn tree_summary(
        &self,
        id: SessionId,
        metadata: &mut HashMap<SessionId, SessionMeta>,
        children: &HashMap<SessionId, Vec<SessionId>>,
        known: &HashSet<(InvocationId, SessionId, SessionId)>,
    ) -> Result<cookie_agent_protocol::SessionTree, EngineError> {
        let meta = metadata.remove(&id).ok_or(SessionError::Missing(id))?;
        let mut subtrees = Vec::new();
        for &child in children.get(&id).into_iter().flatten() {
            if metadata
                .get(&child)
                .is_some_and(|meta| self.visible_tree_child(meta, known))
            {
                subtrees.push(self.tree_summary(child, metadata, children, known)?);
            }
        }
        Ok(cookie_agent_protocol::SessionTree {
            session: self.inner.store.for_clients(meta),
            children: subtrees,
        })
    }
    /// Adopts `id` and resolves the work its adoption found interrupted.
    ///
    /// Adoption schedules delegation recovery instead of running it inline, so
    /// the wait below is what makes the ordering observable: when this returns,
    /// every delegation record under the session's root that the adoption
    /// classified as running without a live run here has been resolved, and the
    /// root's background-delegation capacity reads settled rather than
    /// transiently over-counted.
    ///
    /// The wait happens here, after the actor has replied, and never inside the
    /// `Resume` handler: resolving a recovered delegate goes through its parent
    /// session's mailbox, which is the very mailbox that handler occupies.
    pub async fn resume(&self, id: SessionId) -> Result<SessionMeta, EngineError> {
        let meta = self
            .request(id, |reply| SessionCommand::Resume { reply })
            .await?;
        let root = self.inner.store.root_of(id).unwrap_or(id);
        if !self
            .await_delegation_recovery(root, DELEGATION_RECOVERY_SETTLE_BOUND)
            .await
        {
            eprintln!(
                "session {id} delegation recovery still settling after {DELEGATION_RECOVERY_SETTLE_BOUND:?}"
            );
        }
        self.connect_session(id).await;
        self.drain_queued_input(id).await;
        Ok(self.inner.store.for_clients(meta))
    }
    /// Delegated sessions a revert to `cut` deletes: children whose
    /// reservation the cut removes (and no kept reservation resumes), with all
    /// their descendants. A running one refuses the revert.
    fn reverted_children(
        &self,
        log: &crate::events::EventLog,
        cut: u64,
    ) -> Result<HashSet<SessionId>, EngineError> {
        let mut kept = HashSet::new();
        let mut removed = Vec::new();
        for event in log.history()? {
            let event = event?;
            if let Event::DelegationReserved { reservation, .. } = &event.payload {
                if event.seq <= cut {
                    kept.insert(reservation.child_session_id);
                } else {
                    removed.push(reservation.child_session_id);
                }
            }
        }
        let mut deleted = HashSet::new();
        let mut pending = removed
            .into_iter()
            .filter(|child| !kept.contains(child))
            .collect::<Vec<_>>();
        while let Some(child) = pending.pop() {
            if !deleted.insert(child) {
                continue;
            }
            match self.inner.store.get(child) {
                Ok(projection) if projection.status == SessionStatus::Running => {
                    return Err(EngineError::SessionRunning(child));
                }
                Ok(_) => {}
                // Never published, or already gone: nothing on disk to keep.
                Err(SessionError::Missing(_)) => continue,
                Err(error) => return Err(error.into()),
            }
            pending.extend(
                self.inner
                    .store
                    .children(child)?
                    .into_iter()
                    .map(|summary| summary.session_id),
            );
        }
        Ok(deleted)
    }

    /// Forgets the in-memory state of sessions a revert deletes.
    pub(super) fn forget_deleted_sessions(&self, deleted: &HashSet<SessionId>) {
        if deleted.is_empty() {
            return;
        }
        fn forget<V>(map: &std::sync::Mutex<HashMap<SessionId, V>>, deleted: &HashSet<SessionId>) {
            map.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|session, _| !deleted.contains(session));
        }
        self.kill_deleted_background_jobs(deleted);
        forget(&self.inner.sessions.actors, deleted);
        forget(&self.inner.sessions.producers, deleted);
        forget(&self.inner.skills_runtime.grants, deleted);
        forget(&self.inner.skills_runtime.models, deleted);
        forget(&self.inner.skills_runtime.pending_child, deleted);
        forget(&self.inner.compaction.deferred, deleted);
        forget(&self.inner.compaction.context_token_estimators, deleted);
        forget(&self.inner.deferral_views, deleted);
        forget(&self.inner.delegation.recovery_pending, deleted);
        self.inner
            .delegation
            .by_session
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|child, record| {
                !deleted.contains(child) && !deleted.contains(&record.parent_session_id)
            });
        self.inner
            .delegation
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|child| !deleted.contains(child));
        self.inner.delegation_events.forget_sessions(deleted);
        self.inner.memory_seen.forget_sessions(deleted);
        self.forget_reviews(deleted);
        self.forget_live_waiting(deleted);
        self.inner.store.forget_marks(deleted);
        self.delete_crons_targeting(deleted);
        self.delete_webhooks_targeting(deleted);
        self.delete_forwards_owned_by(deleted);
        // A wait on a deleted subagent ends now rather than at its recheck.
        for session in deleted {
            self.subagent_changed(*session);
        }
    }

    /// Reverts `session_id` to `through_seq`. With `expected_last_seq`, a
    /// session whose log has moved past it is refused with
    /// [`EngineError::StaleRevert`] instead of losing what was added.
    pub async fn revert_session(
        &self,
        session_id: SessionId,
        through_seq: u64,
        _origin: EventOrigin,
        expected_last_seq: Option<u64>,
    ) -> Result<SessionRevertResult, EngineError> {
        self.ensure_appendable(session_id)?;
        // An ACP agent must be able to fork its conversation at the revert
        // point, or the revert is refused before anything changes.
        let log = self.inner.store.get(session_id)?.log.clone();
        {
            let sessions = crate::runtime::acp::lifecycle::AcpSessions::read(
                &log,
                history_cut(&log, through_seq)?,
            )?;
            let known = |record: &cookie_agent_protocol::AcpSessionRecord| {
                self.fork_knowledge(&sessions, record)
            };
            if let Some(reason) = crate::runtime::acp::lifecycle::rewind_refusal(&sessions, &known)
            {
                return Err(EngineError::AcpUnsupported(reason));
            }
        }
        let context_id = crate::plugin::plugin_context_id();
        let mut instructions =
            log.history_range(through_seq + 1..)?
                .find_map_ok(|event| match &event.payload {
                    cookie_agent_protocol::EventPayload::UserInputSubmitted { content } => {
                        Some(content.as_plain_text().into_owned())
                    }
                    _ => None,
                })?;
        let mut instructions_override = None;
        for hooked in self.inner.plugins.interception_plugins(
            cookie_agent_protocol::ExtensionInterceptionHook::SessionBeforeRevert,
        ) {
            let plugin = hooked.name.clone();
            let result = self
                .inner
                .plugins
                .intercept_named::<_, cookie_agent_protocol::ExtensionSessionBeforeRevertResult>(
                    &plugin,
                    cookie_agent_protocol::PLUGIN_INTERCEPT_SESSION_BEFORE_REVERT_METHOD,
                    &cookie_agent_protocol::ExtensionSessionBeforeRevertParams {
                        session_id,
                        context_id: context_id.clone(),
                        through_seq,
                        instructions: instructions.clone(),
                    },
                    Some(session_id),
                    Some(&context_id),
                )
                .await;
            match result {
                Ok(result)
                    if result.action
                        == cookie_agent_protocol::ExtensionSessionBeforeRevertAction::Block =>
                {
                    let reason = result
                        .reason
                        .unwrap_or_else(|| format!("session revert blocked by {plugin}"));
                    self.record_plugin_diagnostic(
                        session_id,
                        plugin,
                        cookie_agent_protocol::PluginDiagnosticKind::HookBlocked,
                        reason.clone(),
                    );
                    return Err(EngineError::SessionOperationBlocked(reason));
                }
                Ok(result)
                    if result.action
                        == cookie_agent_protocol::ExtensionSessionBeforeRevertAction::Override =>
                {
                    if let Some(replacement) = result
                        .instructions_override
                        .filter(|value| !value.trim().is_empty())
                    {
                        instructions = Some(replacement.clone());
                        instructions_override = Some(replacement);
                    } else {
                        self.record_plugin_diagnostic(
                            session_id,
                            plugin,
                            cookie_agent_protocol::PluginDiagnosticKind::InvalidModification,
                            "empty revert instruction override".into(),
                        );
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    if let Some(failure) = self.hook_failed(
                        session_id,
                        &hooked,
                        cookie_agent_protocol::ExtensionInterceptionHook::SessionBeforeRevert,
                        error,
                    ) {
                        return Err(EngineError::PluginHookFailed(failure));
                    }
                }
            }
        }
        let session = session_id;
        let (result, dropped) = self
            .on_actor_async(session, move |engine| async move {
                if !engine.reserve_compaction(session) {
                    return Err(EngineError::SessionRunning(session));
                }
                let result = (|| {
                    let projection = engine.inner.store.get(session)?;
                    if projection.status == SessionStatus::Running {
                        return Err(EngineError::SessionRunning(session));
                    }
                    let tip = projection.log.last_event().map_or(0, |event| event.seq);
                    if expected_last_seq.is_some_and(|expected| expected != tip) {
                        return Err(EngineError::StaleRevert {
                            session_id: session,
                            current_last_seq: tip,
                        });
                    }
                    if through_seq == 0 || through_seq > tip {
                        return Err(SessionError::InvalidSequence {
                            session_id: session,
                            through_seq,
                        }
                        .into());
                    }
                    // A revert removes the events after the cut: the log keeps no
                    // marker, and later appends reuse the freed sequences.
                    let cut = history_cut(&projection.log, through_seq)?;
                    let deleted = engine.reverted_children(&projection.log, cut)?;
                    // The ACP agent remembers what the cut removes: the
                    // session it talks in is left behind (its next turn
                    // branches off it at the revert point), and one whose
                    // every record is cut is deleted.
                    let acp_sessions =
                        crate::runtime::acp::lifecycle::AcpSessions::read(&projection.log, cut)?;
                    let acp_detached = acp_sessions.revert_detached();
                    let acp_removed = acp_sessions.revert_removed();
                    // What the cut events and deleted children referenced is all a
                    // revert can orphan; the sweep below keeps what is still used.
                    let mut dropped = HashSet::new();
                    crate::runtime::artifacts::artifact_references_in_log(
                        &projection.log,
                        cut + 1..,
                        &mut dropped,
                    )?;
                    for child in &deleted {
                        if let Ok(child) = engine.inner.store.get(*child) {
                            crate::runtime::artifacts::artifact_references_in_log(
                                &child.log,
                                ..,
                                &mut dropped,
                            )?;
                        }
                    }
                    engine.inner.store.truncate(session, cut)?;
                    // A failed first review's turn may hold what the cut removed.
                    engine.forget_reviews(&HashSet::from([session]));
                    // The cut can fall inside a run, with its tool calls, internal
                    // agents or approvals still open: close them as a restart would.
                    engine.reconcile_session_with(session, "session reverted")?;
                    for detached in acp_detached {
                        engine.append_direct(
                            session,
                            None,
                            super::event_origin("engine:acp"),
                            Event::AcpSessionUpdated {
                                update: cookie_agent_protocol::AcpSessionUpdate {
                                    detached: Some(detached),
                                    ..Default::default()
                                },
                            },
                        )?;
                    }
                    engine
                        .inner
                        .compaction
                        .context_token_estimators
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&session);
                    engine.rebuild_visible_tree_grants();
                    engine.inner.delegation_events.reconcile_parent(session)?;
                    engine.reconcile_reverted_producers_direct(session)?;
                    engine.hold_after_revert(session)?;
                    engine.forget_deleted_sessions(&deleted);
                    engine
                        .inner
                        .store
                        .delete_children(&deleted.iter().copied().collect::<Vec<_>>())?;
                    Ok((
                        SessionRevertResult {
                            session: engine.inner.store.get(session)?.metadata(),
                            instructions_override,
                        },
                        (dropped, acp_removed),
                    ))
                })();
                engine.release_compaction_direct(session).await;
                result
            })
            .await?;
        let (dropped, acp_removed) = dropped;
        if !acp_removed.is_empty() {
            let engine = self.clone();
            tokio::spawn(async move {
                engine.delete_acp_sessions(session, acp_removed).await;
            });
        }
        self.collect_reverted_artifacts(session, dropped).await;
        Ok(result)
    }

    /// Deletes the artifacts only the reverted events referenced, off the async
    /// workers. A failure leaves orphans behind, never a broken session.
    ///
    /// An upload still leased, or an artifact an input being admitted holds,
    /// is kept: the lease lock is held throughout, so neither can change
    /// while the sweep decides (see [`super::artifacts::uploads`]).
    async fn collect_reverted_artifacts(&self, session: SessionId, dropped: HashSet<String>) {
        if dropped.is_empty() {
            return;
        }
        let engine = self.clone();
        let collected = super::blocking_io::run(move || {
            let leases = engine
                .inner
                .uploads
                .leases
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let held = leases.held(engine.inner.artifacts.tree_for(session));
            let dropped = dropped.difference(&held).cloned().collect();
            engine
                .inner
                .artifacts
                .collect_reverted(session, dropped, || {
                    engine.tree_artifact_references(session)
                })
        })
        .await;
        match collected {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => eprintln!("artifact collection after revert failed: {error}"),
            Err(error) => eprintln!("artifact collection after revert failed: {error}"),
        }
    }

    /// Every artifact reference the logs of `session`'s tree hold, or `None`
    /// while a session of the tree runs and may still add one.
    pub(super) fn tree_artifact_references(
        &self,
        session: SessionId,
    ) -> std::io::Result<Option<HashSet<String>>> {
        let store = &self.inner.store;
        let projection = store.get(session).map_err(std::io::Error::other)?;
        let root = root_id(&projection.meta.origin, session);
        let children = store.tree_child_ids(root).map_err(std::io::Error::other)?;
        // All logs placed in the tree share its blob directory. Even a child
        // with a missing parent can keep a blob reachable.
        let members = std::iter::once(root).chain(children.into_values().flatten());
        let mut seen = HashSet::new();
        let mut references = HashSet::new();
        for id in members.filter(|id| seen.insert(*id)) {
            let projection = match store.get(id) {
                Ok(projection) => projection,
                Err(SessionError::Missing(_)) => continue,
                Err(error) => return Err(std::io::Error::other(error)),
            };
            if projection.status == SessionStatus::Running {
                return Ok(None);
            }
            crate::runtime::artifacts::artifact_references_in_log(
                &projection.log,
                ..,
                &mut references,
            )?;
        }
        Ok(Some(references))
    }
    /// Forks `session_id` through `through_seq`. A retry with the same
    /// `client_fork_id` returns the fork the first request made, for as long
    /// as this engine runs; reusing the key for another fork is
    /// [`EngineError::ForkIdempotencyConflict`].
    pub async fn fork_session(
        &self,
        session_id: SessionId,
        through_seq: u64,
        origin: EventOrigin,
        client_fork_id: Option<cookie_agent_protocol::ClientForkId>,
    ) -> Result<SessionForkResult, EngineError> {
        // A render-only session cannot be continued, so it is not forked either.
        self.ensure_appendable(session_id)?;
        if let Some(client_fork_id) = &client_fork_id
            && let Some(&(forked_through, forked)) = self
                .inner
                .sessions
                .forks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&(session_id, client_fork_id.clone()))
        {
            return if forked_through == through_seq {
                Ok(SessionForkResult { session: forked })
            } else {
                Err(EngineError::ForkIdempotencyConflict)
            };
        }
        let requested_through_seq = through_seq;
        // A fork to just before a message leaves out the run that message
        // starts, as a revert there does.
        let through_seq = {
            let log = self.inner.store.get(session_id)?.log.clone();
            let through_seq = history_cut(&log, through_seq)?;
            // An ACP agent must be able to fork its conversation there, or
            // the fork is refused before anything changes.
            let sessions = crate::runtime::acp::lifecycle::AcpSessions::read(&log, through_seq)?;
            let known = |record: &cookie_agent_protocol::AcpSessionRecord| {
                self.fork_knowledge(&sessions, record)
            };
            if let Some(reason) = crate::runtime::acp::lifecycle::fork_refusal(&sessions, &known) {
                return Err(EngineError::AcpUnsupported(reason));
            }
            through_seq
        };
        let context_id = crate::plugin::plugin_context_id();
        for hooked in self.inner.plugins.interception_plugins(
            cookie_agent_protocol::ExtensionInterceptionHook::SessionBeforeFork,
        ) {
            let plugin = hooked.name.clone();
            let result = self
                .inner
                .plugins
                .intercept_named::<_, cookie_agent_protocol::ExtensionSessionBeforeForkResult>(
                    &plugin,
                    cookie_agent_protocol::PLUGIN_INTERCEPT_SESSION_BEFORE_FORK_METHOD,
                    &cookie_agent_protocol::ExtensionSessionBeforeForkParams {
                        session_id,
                        context_id: context_id.clone(),
                        through_seq,
                    },
                    Some(session_id),
                    Some(&context_id),
                )
                .await;
            match result {
                Ok(result)
                    if result.action == cookie_agent_protocol::ExtensionAllowBlockAction::Block =>
                {
                    let reason = result
                        .reason
                        .unwrap_or_else(|| format!("session fork blocked by {plugin}"));
                    self.record_plugin_diagnostic(
                        session_id,
                        plugin,
                        cookie_agent_protocol::PluginDiagnosticKind::HookBlocked,
                        reason.clone(),
                    );
                    return Err(EngineError::SessionOperationBlocked(reason));
                }
                Ok(_) => {}
                Err(error) => {
                    if let Some(failure) = self.hook_failed(
                        session_id,
                        &hooked,
                        cookie_agent_protocol::ExtensionInterceptionHook::SessionBeforeFork,
                        error,
                    ) {
                        return Err(EngineError::PluginHookFailed(failure));
                    }
                }
            }
        }
        // A fork into a new tree takes the artifacts its history references
        // along, so it never resolves anything in the tree it came from
        // (tree-local D2).
        let mut referenced = HashSet::new();
        crate::runtime::artifacts::artifact_references_in_log(
            &*self.inner.store.log(session_id)?,
            ..=through_seq,
            &mut referenced,
        )?;
        let forked = self.inner.store.fork_with(
            session_id,
            through_seq,
            origin,
            crate::session::ForkHooks {
                prepare_tree: &|tree| {
                    self.inner.artifacts.link_into(
                        session_id,
                        &tree.join(crate::runtime::artifacts::ARTIFACTS_DIR),
                        &referenced,
                    )
                },
                acp_detached: &crate::runtime::acp::lifecycle::fork_detached,
            },
        )?;
        // An ACP agent whose fork takes no fork point forks now, while its
        // conversation still ends at the fork point; when it cannot, the
        // fork is undone and refused.
        let source = self.inner.store.get(session_id)?.log.clone();
        if let Err(error) = self
            .fork_acp_sessions_now(&source, through_seq, forked)
            .await
        {
            self.discard_fork(forked).await;
            return Err(error);
        }
        let producer_state = self.goal_producer_projection(forked)?;
        if producer_state.goal.is_some()
            || producer_state
                .messages
                .iter()
                .any(|message| !message.consumed && !message.discarded)
        {
            self.reconcile_producers(forked).await?;
        }
        if let Some(client_fork_id) = client_fork_id {
            self.inner
                .sessions
                .forks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(
                    (session_id, client_fork_id),
                    (requested_through_seq, forked),
                );
        }
        Ok(SessionForkResult { session: forked })
    }
    /// Deletes `forked`, a fork just made that is refused after all, and
    /// the ACP sessions it opened. A failure leaves it behind as a
    /// session of its own.
    async fn discard_fork(&self, forked: SessionId) {
        match self.inner.store.root_of(forked) {
            Ok(root) if root == forked => {
                if let Ok(projection) = self.inner.store.get(forked) {
                    let tip = projection.meta.last_event_seq;
                    if let Err(error) = self.delete_session(forked, tip).await {
                        eprintln!("refused fork {forked} could not be deleted: {error}");
                    }
                }
            }
            Ok(_) => {
                let records = self.inner.store.get(forked).ok().map(|projection| {
                    projection
                        .log
                        .state()
                        .acp_own_records()
                        .cloned()
                        .collect::<Vec<_>>()
                });
                self.delete_acp_sessions(forked, records.unwrap_or_default())
                    .await;
                self.close_acp_session(forked).await;
                self.forget_deleted_sessions(&HashSet::from([forked]));
                if let Err(error) = self.inner.store.delete_children(&[forked]) {
                    eprintln!("refused fork {forked} could not be deleted: {error}");
                }
            }
            Err(_) => {}
        }
    }

    /// Sets the tree's permission mode and tells every connection,
    /// naming `origin` as who changed it. The root's log records it, so it
    /// survives a restart (approval reviewer spec section 10, f).
    pub async fn set_permission_mode(
        &self,
        session_id: SessionId,
        mode: PermissionMode,
        origin: EventOrigin,
    ) -> Result<(), EngineError> {
        let root = self
            .store_permission_mode(session_id, mode, origin.clone())
            .await?;
        self.inner.store.notify_index_change(
            cookie_agent_protocol::SessionsChangedNotification::PermissionModeChanged {
                root_session_id: root,
                mode,
                changed_by: origin,
            },
        );
        Ok(())
    }

    /// Records `mode` in the log of `session_id`'s root, unless the root's
    /// newest record already says so. Returns the root.
    async fn store_permission_mode(
        &self,
        session_id: SessionId,
        mode: PermissionMode,
        origin: EventOrigin,
    ) -> Result<SessionId, EngineError> {
        let _mutation = self
            .inner
            .approvals
            .permission_overlay_mutation
            .lock()
            .await;
        self.ensure_session_owned(session_id)?;
        let session = self.inner.store.get(session_id)?;
        let root = root_id(&session.meta.origin, session_id);
        if self.inner.store.get(root)?.permission_mode != Some(mode) {
            self.append(root, None, origin, Event::PermissionModeSet { mode })
                .await?;
        }
        Ok(root)
    }

    /// `[approval] default_mode`: the mode a new tree starts in when its
    /// creator names none.
    #[must_use]
    pub fn default_permission_mode(&self) -> PermissionMode {
        self.inner
            .config
            .load()
            .runtime
            .approval
            .default_mode
            .mode()
    }

    /// The permission mode of `session_id`'s tree: its root's newest
    /// record, else the default.
    pub(crate) fn permission_mode(&self, session_id: SessionId) -> PermissionMode {
        self.inner
            .store
            .get(session_id)
            .and_then(|session| {
                let root = root_id(&session.meta.origin, session_id);
                if root == session_id {
                    Ok(session)
                } else {
                    self.inner.store.get(root)
                }
            })
            .ok()
            .and_then(|root| root.permission_mode)
            .unwrap_or_default()
    }
    pub async fn rename_session(
        &self,
        params: SessionRenameParams,
        _origin: EventOrigin,
    ) -> Result<SessionRenameResult, EngineError> {
        let session_id = params.session;
        let reset = matches!(params.change, SessionRenameChange::Reset);
        // A rename appends only `SessionTitleCommitted`, which producer
        // reconciliation never reads.
        let mut result = self
            .on_actor_unreconciled(session_id, move |engine| {
                let projection = engine.inner.store.get(session_id)?;
                if let Some(record) = projection.rename_records.get(&params.client_rename_id) {
                    if record.conflicts_with(&params) {
                        return Err(EngineError::RenameConflict);
                    }
                    return Ok(SessionRenameResult {
                        client_rename_id: params.client_rename_id,
                        session: projection.metadata(),
                    });
                }
                let commit = match params.change {
                    SessionRenameChange::Set { title } => SessionTitleChange::UserSet {
                        title,
                        client_rename_id: params.client_rename_id.clone(),
                    },
                    SessionRenameChange::Clear => SessionTitleChange::UserClear {
                        client_rename_id: params.client_rename_id.clone(),
                    },
                    SessionRenameChange::Reset => SessionTitleChange::UserReset {
                        client_rename_id: params.client_rename_id.clone(),
                    },
                };
                let input_through_seq = projection.log.last_event().map_or(0, |event| event.seq);
                engine.append_direct(
                    session_id,
                    None,
                    super::event_origin("user"),
                    Event::SessionTitleCommitted {
                        input_through_seq,
                        change: commit,
                    },
                )?;
                Ok(SessionRenameResult {
                    client_rename_id: params.client_rename_id,
                    session: engine.inner.store.get(session_id)?.metadata(),
                })
            })
            .await?;
        if reset {
            self.generate_title_after_reset(session_id).await?;
            result.session = self.inner.store.get(session_id)?.metadata();
        }
        Ok(result)
    }
}

/// Where a revert or a fork through `through_seq` cuts the log. A run the
/// cut would leave holding nothing but its start goes too: cutting to just
/// before a message targets the event before it, which is usually that
/// run's `RunStarted`.
fn history_cut(
    log: &crate::events::EventLog,
    through_seq: u64,
) -> Result<u64, crate::events::EventLogError> {
    let mut cut = through_seq;
    loop {
        let mut open = None;
        let mut started = false;
        for event in log.history_range(..=cut)? {
            let event = event?;
            match &event.payload {
                Event::RunStarted { .. } => {
                    open = event.run_id.map(|run| (run, event.seq));
                    started = false;
                }
                Event::RunFinished { .. }
                    if open.is_some_and(|(run, _)| event.run_id == Some(run)) =>
                {
                    open = None;
                }
                Event::UserInputSubmitted { .. }
                | Event::UserInputApplied { .. }
                | Event::ModelAttemptStarted { .. }
                | Event::ToolCallStarted { .. }
                    if open.is_some_and(|(run, _)| event.run_id == Some(run)) =>
                {
                    started = true;
                }
                _ => {}
            }
        }
        match open {
            Some((_, start)) if !started && start > 1 => cut = start - 1,
            _ => return Ok(cut),
        }
    }
}

#[cfg(test)]
fn validated_tree_usage_edge(
    origin: &SessionOrigin,
    child_session_id: SessionId,
    known: &HashSet<(InvocationId, SessionId, SessionId)>,
) -> Option<(SessionId, (SessionId, InvocationId))> {
    match origin {
        SessionOrigin::Delegated {
            parent_session_id,
            invocation_id,
            ..
        } if known.contains(&(*invocation_id, *parent_session_id, child_session_id)) => {
            Some((*parent_session_id, (child_session_id, *invocation_id)))
        }
        _ => None,
    }
}

fn merge_session_tree_usage(
    session_id: SessionId,
    children: &HashMap<SessionId, Vec<(SessionId, InvocationId)>>,
    rollups: &HashMap<SessionId, UsageRollup>,
    usage: &mut UsageRollup,
) -> Result<u64, EngineError> {
    let mut visited = HashSet::new();
    let mut pending = vec![(session_id, None)];
    let mut session_count = 0_u64;
    while let Some((current_id, incoming_invocation)) = pending.pop() {
        if !visited.insert(current_id) {
            let invocation_id = incoming_invocation.expect("only descendants can repeat");
            return Err(
                crate::delegation_events::DelegationEventError::Corrupt(invocation_id).into(),
            );
        }
        if let Some(rollup) = rollups.get(&current_id) {
            crate::usage::merge(usage, rollup);
            session_count = session_count.saturating_add(1);
        }
        if let Some(descendants) = children.get(&current_id) {
            pending.extend(
                descendants
                    .iter()
                    .map(|(child_id, invocation_id)| (*child_id, Some(*invocation_id))),
            );
        }
    }
    Ok(session_count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_session_titles_take_the_template_title_or_leave_it_to_the_model() {
        let template = |title: Option<&str>, title_auto: bool| {
            crate::crons::StoredTemplate::from(cookie_agent_protocol::CronTemplate {
                title: title.map(str::to_owned),
                title_auto,
                ..cookie_agent_protocol::CronTemplate::for_agent(AgentId::new("primary").unwrap())
            })
        };
        let title = |template: &crate::crons::StoredTemplate, generated| {
            run_session_title(template, || "Issues".to_owned(), "42", generated)
                .unwrap()
                .map(|title| title.to_string())
        };
        assert_eq!(
            title(&template(Some("Shop issues"), false), true).as_deref(),
            Some("Shop issues · 42")
        );
        assert_eq!(
            title(&template(None, false), true).as_deref(),
            Some("Issues · 42")
        );
        assert_eq!(title(&template(Some("Shop issues"), true), true), None);
        // Without generated titles, `title_auto` does nothing.
        assert_eq!(
            title(&template(Some("Shop issues"), true), false).as_deref(),
            Some("Shop issues · 42")
        );
        // A long title gives way to the suffix within the limit.
        let long = template(Some(&"é".repeat(96)), false);
        let suffix = "k".repeat(200);
        let made = run_session_title(&long, String::new, &suffix, true)
            .unwrap()
            .unwrap()
            .to_string();
        assert!(made.ends_with(&format!(" · {suffix}")), "{made}");
        assert!(made.len() <= cookie_agent_protocol::SessionTitle::MAX_BYTES);
    }

    #[test]
    fn artifact_tree_walk_refuses_an_unreadable_subagents_listing() {
        use crate::runtime::tests::support::custom_fixture;

        let (fixture, selection) = custom_fixture();
        let engine = &fixture.engine;
        let root = engine.create_session(selection).unwrap().session_id;
        let store = &engine.inner.store;
        store.persist_buffered_session(root).expect("publish root");
        assert_eq!(
            engine.tree_artifact_references(root).unwrap(),
            Some(HashSet::new())
        );

        let subagents = store.resolve_dir(root).unwrap().join("subagents");
        std::fs::write(&subagents, b"not a directory").expect("obstruct subagents listing");
        assert!(
            engine.tree_artifact_references(root).is_err(),
            "failed enumeration must not make the tree appear empty to cleanup"
        );
    }

    #[test]
    fn artifact_tree_walk_keeps_sibling_references_and_defers_for_live_members() {
        use crate::runtime::tests::support::{
            create_buffered_delegated_child, create_buffered_delegated_descendant, custom_fixture,
        };
        use cookie_agent_protocol::{ClientRunId, EventPayload, RunId};

        let (fixture, selection) = custom_fixture();
        let engine = &fixture.engine;
        let root = engine.create_session(selection.clone()).unwrap().session_id;
        let child = create_buffered_delegated_child(engine, root);
        let sibling = create_buffered_delegated_child(engine, root);
        let nested = create_buffered_delegated_descendant(engine, root, sibling, 2);
        let (reference, digest) = engine
            .inner
            .artifacts
            .retain(nested, b"sibling output")
            .unwrap();
        let origin = EventOrigin::new("engine:test").unwrap();
        engine
            .append_direct(
                nested,
                None,
                origin.clone(),
                EventPayload::ProducerMessageAccepted {
                    message_id: cookie_agent_protocol::ProducerMessageId::new_v7(),
                    producer_owner: cookie_agent_protocol::ProducerOwner::Tool {
                        tool_call_id: cookie_agent_protocol::ToolCallId::new_v7(),
                    },
                    mode: cookie_agent_protocol::ProducerDeliveryMode::Steer,
                    idempotency_key: cookie_agent_protocol::ProducerIdempotencyKey::new("job")
                        .unwrap(),
                    description: cookie_agent_protocol::SafeDisplayText::new("Background job")
                        .unwrap(),
                    body: reference.uri.into(),
                    reminder: None,
                    agent_hop: None,
                    retained_output: None,
                },
            )
            .unwrap();
        assert_eq!(
            engine.tree_artifact_references(child).unwrap(),
            Some(HashSet::from([digest]))
        );

        let live = create_buffered_delegated_descendant(engine, root, sibling, 2);
        let projection = engine.inner.store.get(live).unwrap();
        let EventPayload::SessionCreated {
            creation_agent,
            revisions,
            ..
        } = projection.log.events()[0].payload.clone()
        else {
            panic!("expected creation record");
        };
        engine
            .append_direct(
                live,
                Some(RunId::new_v7()),
                origin,
                EventPayload::RunStarted {
                    client_run_id: ClientRunId::new("live").unwrap(),
                    selection,
                    agent: creation_agent,
                    revisions: Some(revisions),
                    internal_agents: crate::test_support::internal_agent_definitions(),
                    input_through_seq: 1,
                },
            )
            .unwrap();
        assert_eq!(engine.tree_artifact_references(child).unwrap(), None);
    }

    #[test]
    fn malformed_usage_tree_cycle_is_reported_as_delegation_corruption() {
        let first = SessionId::new_v7();
        let second = SessionId::new_v7();
        let first_to_second = InvocationId::new_v7();
        let second_to_first = InvocationId::new_v7();
        let first_run = cookie_agent_protocol::RunId::new_v7();
        let second_run = cookie_agent_protocol::RunId::new_v7();
        let first_origin = SessionOrigin::Delegated {
            root_session_id: first,
            parent_session_id: second,
            parent_run_id: second_run,
            parent_tool_call_id: cookie_agent_protocol::ToolCallId::new_v7(),
            invocation_id: second_to_first,
            depth: 2,
        };
        let second_origin = SessionOrigin::Delegated {
            root_session_id: first,
            parent_session_id: first,
            parent_run_id: first_run,
            parent_tool_call_id: cookie_agent_protocol::ToolCallId::new_v7(),
            invocation_id: first_to_second,
            depth: 1,
        };
        let known = HashSet::from([
            (first_to_second, first, second),
            (second_to_first, second, first),
        ]);
        let mut children: HashMap<SessionId, Vec<(SessionId, InvocationId)>> = HashMap::new();
        for (session_id, origin) in [(first, first_origin), (second, second_origin)] {
            let (parent_id, edge) = validated_tree_usage_edge(&origin, session_id, &known)
                .expect("matching origin and reservation triple");
            children.entry(parent_id).or_default().push(edge);
        }
        let rollups = HashMap::from([
            (first, UsageRollup::default()),
            (second, UsageRollup::default()),
        ]);
        let error =
            merge_session_tree_usage(first, &children, &rollups, &mut UsageRollup::default())
                .expect_err("cycle must fail");
        assert!(matches!(
            error,
            EngineError::DelegationEvents(
                crate::delegation_events::DelegationEventError::Corrupt(invocation_id)
            ) if invocation_id == second_to_first
        ));
    }
}
