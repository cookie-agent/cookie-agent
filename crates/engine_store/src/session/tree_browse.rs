//! Display-only tree snapshots. Nothing here loads recovery state, takes
//! ownership, repairs the child index, or opens a writer.

use super::*;

struct BrowseSession {
    meta: SessionMeta,
    facts: Option<BrowseFacts>,
    /// A resident or already parsed log. Needed lazily for visibility when
    /// the session is a parent or a legacy child with no reservation.
    log: Option<Arc<EventLog>>,
}

impl SessionStore {
    /// Browse a tree from live or persisted metadata. A stale/missing cache
    /// falls back to just that log. Legacy metadata can still answer ordinary
    /// child rows; only parents and unreserved (possibly ACP) children need
    /// their logs for visibility if the cache has no display facts.
    pub fn browse_tree(&self, id: SessionId) -> Result<SessionTree, SessionError> {
        if let Some(at) = self.archived_location(id) {
            return self.archived_tree(id, at);
        }
        let root = self.root_of(id)?;
        let mut sessions = HashMap::new();
        let mut children: HashMap<SessionId, Vec<SessionId>> = HashMap::new();
        let mut members = self.scan_child_dirs(root, true)?;
        // A buffered child can be visible in this process before it has a
        // directory. Nonresident members must still be on disk.
        members.extend(
            self.tree_members(root)
                .into_iter()
                .filter(|member| self.get_resident(*member).is_some()),
        );
        members.sort_unstable();
        members.dedup();
        for child in members {
            if child == root || self.is_indexed_root(child) {
                continue;
            }
            let dir = self.path_for(SessionLocation::Child { root }, child);
            // A directory not yet published, or deleted since the scan, is
            // not a candidate. Buffered children have a live projection.
            let Some(session) = self.browse_session(child, &dir)? else {
                continue;
            };
            if let SessionOrigin::Delegated {
                root_session_id,
                parent_session_id,
                ..
            } = session.meta.origin
                && root_session_id == root
            {
                children.entry(parent_session_id).or_default().push(child);
                sessions.insert(child, session);
            }
        }
        // Archived subagents join from the tree index.
        for member in self.archived_members(root) {
            let meta = member.summary.meta;
            if let SessionOrigin::Delegated {
                parent_session_id, ..
            } = meta.origin
            {
                children
                    .entry(parent_session_id)
                    .or_default()
                    .push(meta.session_id);
                sessions.insert(
                    meta.session_id,
                    BrowseSession {
                        meta,
                        facts: None,
                        log: None,
                    },
                );
            }
        }
        if id == root {
            let session = self
                .browse_session(root, &self.tree_root_dir(root))?
                .ok_or(SessionError::Missing(id))?;
            sessions.insert(root, session);
        }
        self.browse_subtree(root, id, &mut sessions, &children)
    }

    fn browse_session(
        &self,
        id: SessionId,
        dir: &Path,
    ) -> Result<Option<BrowseSession>, SessionError> {
        if let Some(session) = self.get_resident(id) {
            return Ok(Some(BrowseSession {
                meta: session.meta.clone(),
                facts: None,
                log: Some(session.log.clone()),
            }));
        }
        if let Some((meta, facts)) = read_browse_cache(dir)
            && meta.session_id == id
        {
            return Ok(Some(BrowseSession {
                meta,
                facts,
                log: None,
            }));
        }
        let log = match self.read_only_log(id, dir.join(EVENTS_FILE)) {
            Ok(log) => log,
            Err(SessionError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        Ok(Some(BrowseSession {
            meta: projection(log.clone())?.meta.clone(),
            facts: None,
            log: Some(log),
        }))
    }

    fn browse_log(
        &self,
        root: SessionId,
        session: &BrowseSession,
    ) -> Result<Arc<EventLog>, SessionError> {
        if let Some(log) = &session.log {
            return Ok(log.clone());
        }
        let id = session.meta.session_id;
        let location = if id == root {
            SessionLocation::Root
        } else {
            SessionLocation::Child { root }
        };
        self.read_only_log(id, self.path_for(location, id).join(EVENTS_FILE))
    }

    fn browse_subtree(
        &self,
        root: SessionId,
        id: SessionId,
        sessions: &mut HashMap<SessionId, BrowseSession>,
        children: &HashMap<SessionId, Vec<SessionId>>,
    ) -> Result<SessionTree, SessionError> {
        // Consume each member once, even if bad metadata describes a cycle.
        let session = sessions.remove(&id).ok_or(SessionError::Missing(id))?;
        let mut membership = None;
        let mut subtrees = Vec::new();
        for &child in children.get(&id).into_iter().flatten() {
            let Some(candidate) = sessions.get(&child) else {
                continue;
            };
            let SessionOrigin::Delegated { invocation_id, .. } = candidate.meta.origin else {
                continue;
            };
            let acp = candidate
                .facts
                .as_ref()
                .map(|facts| facts.acp_subagent)
                .or_else(|| candidate.log.as_ref().map(|log| log.is_acp_subagent()));
            // An archived session was shown when it was archived.
            let visible = if acp == Some(true) || candidate.meta.archived_at.is_some() {
                true
            } else {
                let known = match &session.facts {
                    Some(facts) => &facts.children,
                    None => match &membership {
                        Some(known) => known,
                        None => membership.insert(crate::delegation_events::browse_membership(
                            id,
                            self.browse_log(root, &session)?.as_ref(),
                        )),
                    },
                };
                known.get(&invocation_id) == Some(&child)
                    || (acp.is_none()
                        && self
                            .browse_log(root, candidate)
                            .is_ok_and(|log| log.is_acp_subagent()))
            };
            if visible {
                subtrees.push(self.browse_subtree(root, child, sessions, children)?);
            }
        }
        Ok(SessionTree {
            session: self.for_clients(session.meta),
            children: subtrees,
        })
    }
}
