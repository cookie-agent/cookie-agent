//! Archiving sessions (`docs/site/specs/large-sessions.md` section 3): the
//! Archive action for roots, automatic archiving on the idle sweep, and
//! unarchiving, by the user or by a `send_message` to an archived subagent.

use std::collections::HashSet;
use std::time::Duration;

use cookie_agent_protocol::{EventPayload as Event, SessionId, SessionMeta, SessionOrigin};
use jiff::Timestamp;

use crate::runtime::{Engine, EngineError, event_origin};
use crate::session::{ArchivedMember, SessionError};

/// The origin of the records archiving writes.
const ARCHIVE_ORIGIN: &str = "engine:archive";
/// The most archives one sweep makes: each packs its logs, which takes a
/// moment, and the sweep has other work.
const ARCHIVES_PER_SWEEP: usize = 4;
/// Roots are checked every this many sweeps (ten minutes): it reads every
/// month's activity journal.
pub(in crate::runtime) const ROOT_ARCHIVE_PASSES: u32 = 10;

/// Who unarchived a session, as its log records it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnarchivedBy {
    /// The user, from a client.
    User,
    /// A session that sent the archived one a message.
    Message(SessionId),
}

/// Why a session cannot be archived now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArchiveBlocker {
    Running,
    Waiting,
    Queued,
    Background,
}

impl ArchiveBlocker {
    /// The state as the refusal names it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Waiting => "waiting for approval or input",
            Self::Queued => "queued",
            Self::Background => "background work",
        }
    }
}

/// The sessions of `tree`, `head`'s subtree first-to-last in tree order,
/// leaving out those already archived.
fn live_members(tree: &cookie_agent_protocol::SessionTree, out: &mut Vec<SessionMeta>) {
    if tree.session.archived_at.is_some() {
        return;
    }
    out.push(tree.session.clone());
    for child in &tree.children {
        live_members(child, out);
    }
}

fn all_members(tree: &cookie_agent_protocol::SessionTree, out: &mut Vec<SessionMeta>) {
    out.push(tree.session.clone());
    for child in &tree.children {
        all_members(child, out);
    }
}

impl Engine {
    /// `session.archive`: archives the root `session_id` with its whole tree
    /// and returns the sessions archived, the root first. Refused for a
    /// subagent ([`EngineError::NotARootSession`]) and while anything in
    /// the tree is active ([`EngineError::SessionTreeActive`]). An archived
    /// root answers with nothing archived.
    pub async fn archive_session(
        &self,
        session_id: SessionId,
    ) -> Result<Vec<SessionId>, EngineError> {
        self.ensure_not_shutting_down()?;
        if self.inner.store.archived_location(session_id).is_some() {
            return Ok(Vec::new());
        }
        let root = self.inner.store.root_of(session_id)?;
        if root != session_id {
            return Err(EngineError::NotARootSession {
                session_id,
                root_session_id: root,
            });
        }
        self.archive_subtree(root).await
    }

    /// The first session of `members` that is active, and how.
    pub(crate) fn archive_blocker(
        &self,
        members: &[SessionId],
    ) -> Option<(SessionId, ArchiveBlocker)> {
        let set = members.iter().copied().collect::<HashSet<_>>();
        if let Some(busy) = self.busy_member(&set) {
            return Some((busy, ArchiveBlocker::Running));
        }
        for member in members {
            let member = *member;
            if !self.background_calls(member).is_empty() || self.acp_background_pending(member) {
                return Some((member, ArchiveBlocker::Background));
            }
            if self.delegation_can_wake(member) {
                return Some((member, ArchiveBlocker::Running));
            }
            if self.producers_pin_session(member) {
                return Some((member, ArchiveBlocker::Queued));
            }
            if let Some(session) = self.inner.store.get_resident(member) {
                if !session.meta.needs_you.is_empty()
                    || self
                        .inner
                        .approvals
                        .pending
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .keys()
                        .any(|(pending, _)| *pending == member)
                {
                    return Some((member, ArchiveBlocker::Waiting));
                }
                if !session.log.state().runless_pending_inputs().is_empty() {
                    return Some((member, ArchiveBlocker::Queued));
                }
                if self.session_has_work_going(&session) {
                    return Some((member, ArchiveBlocker::Running));
                }
            } else if let Ok(summary) = self.inner.store.summary(member) {
                let meta = summary.meta;
                if !meta.waiting_on.is_empty() || !meta.needs_you.is_empty() {
                    return Some((member, ArchiveBlocker::Waiting));
                }
                if !meta.queue.is_empty() {
                    return Some((member, ArchiveBlocker::Queued));
                }
                if meta.status == cookie_agent_protocol::SessionStatus::Running {
                    return Some((member, ArchiveBlocker::Running));
                }
            }
        }
        None
    }

    /// Archives `head` with everything below it: a root with its whole
    /// tree, or a subagent with its subtree. The sessions leave memory
    /// first. Returns the sessions archived, the head first.
    pub(crate) async fn archive_subtree(
        &self,
        head: SessionId,
    ) -> Result<Vec<SessionId>, EngineError> {
        let root = self.inner.store.root_of(head)?;
        let tree = self.tree(head)?;
        let mut metas = Vec::new();
        live_members(&tree, &mut metas);
        if metas.is_empty() {
            return Ok(Vec::new());
        }
        let ids = metas.iter().map(|meta| meta.session_id).collect::<Vec<_>>();
        let delegation_admission = self.inner.delegation.admission.lock().await;
        let residency = self.lock_residency("archiving", head).await;
        if let Some((busy, state)) = self.archive_blocker(&ids) {
            return Err(EngineError::SessionTreeActive {
                session_id: head,
                active_session_id: busy,
                state: state.as_str(),
            });
        }
        for member in &ids {
            self.drain_actor(*member).await?;
        }
        if let Some((busy, state)) = self.archive_blocker(&ids) {
            return Err(EngineError::SessionTreeActive {
                session_id: head,
                active_session_id: busy,
                state: state.as_str(),
            });
        }
        // Each session's final result, read before it leaves memory.
        let mut members = Vec::with_capacity(ids.len());
        for id in &ids {
            let store = self.inner.store.clone();
            let id = *id;
            let member =
                crate::blocking::off_worker(move || -> Result<ArchivedMember, EngineError> {
                    let result = store.last_text(id)?;
                    Ok(ArchivedMember {
                        summary: store.summary(id)?,
                        result: (!result.is_empty()).then_some(result),
                        terminal_runs: std::collections::BTreeMap::new(),
                    })
                })?;
            members.push(member);
        }
        // Page the subtree out, children first.
        let mut closing = Vec::new();
        for id in ids.iter().rev() {
            let Some(session) = self.inner.store.get_resident(*id) else {
                continue;
            };
            let last_event_seq = session.meta.last_event_seq;
            drop(session);
            self.inner
                .sessions
                .actors
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(id);
            if !self.inner.store.evict(*id)? {
                // A session never written to disk has nothing to pack.
                return Err(EngineError::Session(SessionError::Missing(*id)));
            }
            self.inner
                .store
                .notify_evicted_subscribers(*id, last_event_seq);
            closing.extend(self.take_acp_session_to_close(*id));
        }
        if head == root {
            // What the tree's load handed over goes, as when it is paged
            // out whole: unarchiving loads it again and hands it over anew.
            self.forget_evicted_tree(root, &ids);
        }
        // Refresh the summaries: paging out wrote each session's last state.
        for member in &mut members {
            if let Ok(summary) = self.inner.store.summary(member.session_id()) {
                member.summary = summary;
            }
        }
        let store = self.inner.store.clone();
        let archived =
            crate::blocking::off_worker(move || -> Result<Vec<SessionId>, EngineError> {
                if head == root {
                    store.archive_root(root, members)?;
                } else {
                    store.archive_subagent(root, members)?;
                }
                Ok(ids)
            })?;
        for id in &archived {
            self.clear_evicted_session_caches(*id);
            self.inner
                .sessions
                .actors
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(id);
        }
        drop(residency);
        drop(delegation_admission);
        self.finish_evicted_acp_sessions(closing).await;
        if head == root {
            // The tree's own processes of per-session runtimes stop.
            self.inner.runtimes.retire_owner(root).await;
        }
        Ok(archived)
    }

    /// Unarchives the archive that holds `session_id` and returns the
    /// sessions it brought back, the archive's head first; nothing when it
    /// is not archived. The head's log records who unarchived it, which also
    /// restarts its clock for automatic archiving.
    pub async fn unarchive_session(
        &self,
        session_id: SessionId,
        by: UnarchivedBy,
    ) -> Result<Vec<SessionId>, EngineError> {
        self.ensure_not_shutting_down()?;
        let Some(at) = self.inner.store.archived_location(session_id) else {
            return Ok(Vec::new());
        };
        let restored = {
            let _residency = self.lock_residency("unarchiving", at.root).await;
            let store = self.inner.store.clone();
            crate::blocking::off_worker(move || store.unarchive(session_id))?
        };
        let message = match by {
            UnarchivedBy::User => "Unarchived by the user.".to_owned(),
            UnarchivedBy::Message(sender) => {
                format!("Unarchived by session {sender} to deliver its message.")
            }
        };
        let detail = serde_json::json!({
            "unarchived_by": match by {
                UnarchivedBy::User => serde_json::Value::from("user"),
                UnarchivedBy::Message(sender) => serde_json::Value::from(sender.to_string()),
            },
            "sessions": restored.iter().map(ToString::to_string).collect::<Vec<_>>(),
        });
        let head = restored.first().copied().unwrap_or(at.head);
        self.append(
            head,
            None,
            event_origin(ARCHIVE_ORIGIN),
            Event::Diagnostic {
                source: cookie_agent_protocol::DiagnosticSource::engine("archive")
                    .expect("static diagnostic source is valid"),
                kind: cookie_agent_protocol::EngineDiagnosticKind::SessionUnarchived.label(),
                message,
                count: None,
                detail: Some(detail),
            },
        )
        .await?;
        Ok(restored)
    }

    /// Unarchives the archived subagent `recipient` for a message `sender`
    /// sends it, through every archive it is packed in, and returns the
    /// sessions brought back; nothing when it is not archived.
    pub(crate) async fn unarchive_for_message(
        &self,
        recipient: SessionId,
        sender: SessionId,
    ) -> Result<Vec<SessionId>, EngineError> {
        let mut restored = Vec::new();
        // Each pass opens one level of nesting; trees are never this deep.
        for _ in 0..64 {
            if self.archived_member(recipient).is_none() {
                break;
            }
            restored.extend(
                self.unarchive_session(recipient, UnarchivedBy::Message(sender))
                    .await?,
            );
        }
        Ok(restored)
    }

    /// The tree index's entry for the archived session `session_id`.
    pub(crate) fn archived_member(&self, session_id: SessionId) -> Option<ArchivedMember> {
        self.inner.store.archived_member(session_id)
    }

    /// An archived session as `session.get` shows it: its listing entry,
    /// and what its Archived page shows. `None` when it is not archived.
    #[must_use]
    pub fn archived_session(
        &self,
        session_id: SessionId,
    ) -> Option<(SessionMeta, cookie_agent_protocol::SessionArchive)> {
        let at = self.inner.store.archived_location(session_id)?;
        let member = self.inner.store.archived_member(session_id)?;
        let meta = self.client_session_meta(
            self.inner.store.for_clients(member.summary.meta),
            |project| self.project_exists(project),
        );
        Some((
            meta,
            cookie_agent_protocol::SessionArchive {
                archived_with: at.head,
                result: member.result,
            },
        ))
    }

    /// The sessions automatic archiving never takes: those an enabled cron
    /// job or webhook targets.
    fn scheduled_targets(&self) -> HashSet<SessionId> {
        let mut targets = self
            .inner
            .crons
            .jobs()
            .into_iter()
            .filter(|job| job.enabled)
            .filter_map(|job| job.target.session())
            .collect::<HashSet<_>>();
        targets.extend(
            self.inner
                .webhooks
                .webhooks()
                .into_iter()
                .filter(|webhook| webhook.enabled)
                .filter_map(|webhook| webhook.target.session()),
        );
        targets
    }

    /// The idle sweep's archiving (section 3.3): superseded idle subagents
    /// of the trees in memory every sweep, and idle roots when
    /// `check_roots`. Returns the heads archived.
    pub(in crate::runtime) async fn archive_idle_sessions(
        &self,
        check_roots: bool,
    ) -> Vec<SessionId> {
        let config = self.inner.config.load().runtime.sessions.archive;
        if !config.auto {
            return Vec::new();
        }
        let now = Timestamp::now();
        let protected = self.scheduled_targets();
        let mut archived = Vec::new();
        let candidates = self.idle_subagent_candidates(
            now,
            config.subagent_idle(),
            config.newer_subagents(),
            &protected,
        );
        for head in candidates.into_iter().take(ARCHIVES_PER_SWEEP) {
            match self.archive_subtree(head).await {
                Ok(ids) if !ids.is_empty() => archived.push(head),
                Ok(_) | Err(EngineError::SessionTreeActive { .. }) => {}
                Err(error) => eprintln!("cookie-agent: subagent {head} was not archived: {error}"),
            }
        }
        if check_roots && archived.len() < ARCHIVES_PER_SWEEP {
            let roots = self.idle_root_candidates(now, config.root_idle(), &protected);
            for root in roots.into_iter().take(ARCHIVES_PER_SWEEP - archived.len()) {
                match self.archive_subtree(root).await {
                    Ok(ids) if !ids.is_empty() => archived.push(root),
                    Ok(_) | Err(EngineError::SessionTreeActive { .. }) => {}
                    Err(error) => {
                        eprintln!("cookie-agent: session {root} was not archived: {error}");
                    }
                }
            }
        }
        archived
    }

    /// Whether `idle` has passed since `last`; no limit always has.
    fn idle_for(now: Timestamp, last: Timestamp, idle: Duration) -> bool {
        idle.is_zero()
            || Duration::try_from(now.duration_since(last)).is_ok_and(|since| since > idle)
    }

    /// The subagents of the trees in memory that section 3.3 archives:
    /// superseded, idle for `idle` with their subtree, nothing pending, not
    /// targeted by a schedule and not open in a client.
    fn idle_subagent_candidates(
        &self,
        now: Timestamp,
        idle: Duration,
        newer: Option<u64>,
        protected: &HashSet<SessionId>,
    ) -> Vec<SessionId> {
        let roots = self
            .inner
            .store
            .all()
            .iter()
            .map(|session| match session.meta.origin {
                SessionOrigin::Root => session.meta.session_id,
                SessionOrigin::Delegated {
                    root_session_id, ..
                } => root_session_id,
            })
            .collect::<HashSet<_>>();
        let mut candidates = Vec::new();
        for root in roots {
            let Ok(tree) = self.tree(root) else {
                continue;
            };
            self.collect_idle_subagents(&tree, now, idle, newer, protected, &mut candidates);
        }
        candidates
    }

    fn collect_idle_subagents(
        &self,
        parent: &cookie_agent_protocol::SessionTree,
        now: Timestamp,
        idle: Duration,
        newer: Option<u64>,
        protected: &HashSet<SessionId>,
        out: &mut Vec<SessionId>,
    ) {
        // Every child the parent delegated counts toward superseding, the
        // archived ones too; ids are created in time order.
        let mut order = parent
            .children
            .iter()
            .map(|child| child.session.session_id)
            .collect::<Vec<_>>();
        order.sort_unstable();
        for child in &parent.children {
            if child.session.archived_at.is_some() {
                continue;
            }
            let position = order
                .iter()
                .position(|id| *id == child.session.session_id)
                .unwrap_or(0);
            let newer_count = (order.len() - position - 1) as u64;
            let superseded = newer.is_none_or(|needed| newer_count >= needed);
            let mut subtree = Vec::new();
            all_members(child, &mut subtree);
            let last = subtree
                .iter()
                .map(|meta| meta.last_activity)
                .max()
                .unwrap_or(child.session.last_activity);
            let ids = subtree
                .iter()
                .filter(|meta| meta.archived_at.is_none())
                .map(|meta| meta.session_id)
                .collect::<Vec<_>>();
            // A held one is kept, as a held root is, without reading its log
            // for what waits in it.
            let eligible = superseded
                && Self::idle_for(now, last, idle)
                && subtree.iter().all(|meta| meta.held.is_none())
                && ids
                    .iter()
                    .all(|id| !protected.contains(id) && !self.inner.store.has_live_tail(*id))
                && self.archive_blocker(&ids).is_none();
            if eligible {
                out.push(child.session.session_id);
            } else {
                self.collect_idle_subagents(child, now, idle, newer, protected, out);
            }
        }
    }

    /// The roots section 3.3 archives: idle for `idle` with their whole
    /// tree, not in memory, pinned, unread, scheduled or pending.
    fn idle_root_candidates(
        &self,
        now: Timestamp,
        idle: Duration,
        protected: &HashSet<SessionId>,
    ) -> Vec<SessionId> {
        let busy = self.busy_roots();
        let pinned = self.inner.store.pinned_ids();
        let unread = self.inner.store.unread_ids();
        let mut roots = self
            .inner
            .store
            .list_roots()
            .into_iter()
            .filter(|meta| {
                let id = meta.session_id;
                meta.archived_at.is_none()
                    && !meta.pinned
                    && !pinned.contains(&id)
                    && !unread.contains(&id)
                    && !busy.contains(&id)
                    && !protected.contains(&id)
                    && meta.status != cookie_agent_protocol::SessionStatus::Running
                    && meta.waiting_on.is_empty()
                    && meta.needs_you.is_empty()
                    && meta.queue.is_empty()
                    && meta.held.is_none()
                    && !self.inner.store.is_resident(id)
                    && Self::idle_for(now, meta.last_activity, idle)
            })
            .collect::<Vec<_>>();
        // Oldest first.
        roots.sort_by_key(|meta| meta.last_activity);
        roots
            .into_iter()
            .filter(|meta| {
                let id = meta.session_id;
                let Some(tree) = self.inner.store.tree_activity(id) else {
                    return false;
                };
                Self::idle_for(now, tree.last_activity, idle)
                    && !tree.pending
                    && tree
                        .members
                        .iter()
                        .all(|member| !protected.contains(member))
            })
            .map(|meta| meta.session_id)
            .collect()
    }
}
