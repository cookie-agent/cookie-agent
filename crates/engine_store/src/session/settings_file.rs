//! A session's `settings.json`, beside its log
//! (`docs/site/specs/session-setup.md` section 4).

use std::{io, path::Path, sync::Arc};

use cookie_agent_protocol::{
    EventOrigin, EventPayload, HISTORY_FORMAT, SessionId, SessionOrigin, SessionSettings,
    StoredEvent,
};

use super::{
    FoldStep, Observed, SessionError, SessionProjection,
    cache::{CacheSync, replace_cache_file},
    publication::Pending,
    refold,
};

/// The file's name in a session's folder.
pub const SETTINGS_FILE: &str = "settings.json";

/// The settings file in `directory`, `None` when it has none. A file that
/// does not read fails, as a damaged log record does: it is not a cache, and
/// nothing rebuilds it.
pub(super) fn read(directory: &Path) -> Result<Option<SessionSettings>, SessionError> {
    let path = directory.join(SETTINGS_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(source) if source.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(SessionError::Io { path, source }),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| SessionError::Json { path, source })
}

/// Replaces the settings file in `directory` with `settings`: staged,
/// synced, renamed over, and the folder synced.
pub(super) fn write(directory: &Path, settings: &SessionSettings) -> Result<(), SessionError> {
    let path = directory.join(SETTINGS_FILE);
    let bytes = serde_json::to_vec_pretty(settings).map_err(|source| SessionError::Json {
        path: path.clone(),
        source,
    })?;
    replace_cache_file(&path, &bytes, CacheSync::Durable)
}

/// Makes `settings` `projection`'s: counts the write, and writes the file
/// when the session is in one. Returns whether what `SessionMeta.settings`
/// reports changed.
pub(super) fn write_settings(
    projection: &mut SessionProjection,
    mut settings: SessionSettings,
) -> Result<bool, SessionError> {
    settings.version = SessionSettings::VERSION;
    settings.revision += 1;
    // Suggestions change no rule, so no approval depends on them.
    let before = &projection.settings().permission_overlay;
    if settings.permission_overlay.rules != before.rules
        || settings.permission_overlay.reviewer_rules != before.reviewer_rules
    {
        settings.overlay_revision = settings.revision;
    }
    if projection.log.is_persisted()
        && let Some(directory) = projection.log.path().parent()
    {
        write(directory, &settings)?;
    }
    Ok(projection.set_settings(settings))
}

/// The model a revert leaves `projection`, whose log was just cut: its last
/// kept run's selection, on the fallback it settled on, as the log's model
/// fold holds it; none when no run is kept (section 4.4).
pub(super) fn reverted_model(
    projection: &SessionProjection,
) -> Option<cookie_agent_protocol::SessionModelSettings> {
    let state = projection.log.state();
    state.latest_run_started()?;
    let model = state.model();
    Some(cookie_agent_protocol::SessionModelSettings {
        selection: model.selection.clone()?,
        choice: None,
        settled_fallback: model.successful_fallback,
    })
}

impl super::SessionStore {
    /// Changes `id`'s settings with `change` and writes them, under the
    /// session's slot as an append takes it (section 4.2). The process must
    /// own the session. A session not in a file yet keeps them in memory
    /// until it is. Returns the settings written.
    pub fn update_settings(
        &self,
        id: SessionId,
        change: impl FnOnce(&mut SessionSettings),
    ) -> Result<SessionSettings, SessionError> {
        let mut change = Some(change);
        self.ensure_tree_for(id)?;
        loop {
            let mutation = self.lock_session(id);
            self.ensure_open()?;
            let capability = self.write_capability(id, false)?;
            // Never wait for a cold reopen under the slot: the reopen takes it.
            let Some(current) = self.get_resident(id) else {
                drop(mutation);
                self.get(id)?;
                continue;
            };
            let mut projection = (*current).clone();
            let raised = self.raise_history_format(id, &mut projection, &capability)?;
            self.publish_raised(id, raised, &projection.meta);
            let mut settings = projection.settings().clone();
            (change.take().expect("changed once"))(&mut settings);
            // Rules and tool choices make a session not in a file yet worth
            // keeping, as the records they replace did.
            let persists = !projection.log.is_persisted()
                && (settings.permission_overlay != projection.settings().permission_overlay
                    || settings.tool_exposure != projection.settings().tool_exposure);
            let changed = self.write_settings_locked(id, projection, settings)?;
            if persists && let Some(projection) = self.get_resident(id) {
                self.persist_buffered(id, &projection)?;
                self.journal_root(&projection.meta);
            }
            if changed {
                let meta = self.get_resident(id).map(|session| session.meta.clone());
                if let Some(meta) = meta {
                    self.queue_publication(id, Pending::Upserted { meta });
                }
            }
            let written = self
                .get_resident(id)
                .map(|session| session.settings().clone())
                .ok_or(SessionError::Missing(id))?;
            return Ok(written);
        }
    }

    /// Adds `grant` to the grants of its tree, which its root's settings
    /// hold, and to what the loaded tree reports.
    pub fn commit_tree_grant(
        &self,
        grant: cookie_agent_protocol::TreeApprovalGrant,
    ) -> Result<(), SessionError> {
        let root = grant.root_session_id;
        self.update_settings(root, |settings| {
            if !settings
                .tree_grants
                .iter()
                .any(|known| known.grant_id == grant.grant_id)
            {
                settings.tree_grants.push(grant.clone());
            }
        })?;
        if let Some(state) = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(&root)
            && !state
                .grants
                .iter()
                .any(|known| known.grant_id == grant.grant_id)
        {
            state.grants.push(grant);
        }
        Ok(())
    }

    /// Writes `settings` as `projection`'s, the resident `id` copied under
    /// its slot, and installs the result: counts the write, writes the file
    /// when the session is in one, and refreshes its `metadata` cache.
    /// Returns whether what clients list changed, which the caller
    /// publishes.
    pub(super) fn write_settings_locked(
        &self,
        id: SessionId,
        mut projection: SessionProjection,
        settings: SessionSettings,
    ) -> Result<bool, SessionError> {
        let changed = write_settings(&mut projection, settings)?;
        let log = Arc::clone(&projection.log);
        let meta = projection.meta.clone();
        {
            let mut residency = self
                .residency
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            residency.resident.insert(id, Arc::new(projection));
            residency.evicted.remove(&id);
        }
        if changed && log.is_persisted() {
            self.refresh_meta_cache(id, &meta, &log)?;
        }
        Ok(changed)
    }

    /// Moves `id`'s model where `payload`, a record just appended, moved the
    /// run: a run that started on another selection than the session's (a
    /// template's, or the list's head for a model that was gone), or a turn
    /// that settled on a fallback (section 4.2, the one engine write).
    /// Returns whether what clients list changed.
    pub(super) fn follow_run_model(
        &self,
        id: SessionId,
        payload: &EventPayload,
    ) -> Result<bool, SessionError> {
        let Some(resident) = self.get_resident(id) else {
            return Ok(false);
        };
        if resident.log.history_format() < Some(HISTORY_FORMAT) {
            return Ok(false);
        }
        let current = resident.settings().model.clone();
        let selection = current
            .as_ref()
            .map_or(&resident.meta.creation_selection, |model| &model.selection);
        let moved = match payload {
            EventPayload::RunStarted {
                selection: started, ..
            } if started != selection => (started.clone(), false),
            EventPayload::ModelTurnCommitted { .. } => {
                let state = resident.log.state();
                match &state.model().selection {
                    Some(settled) if state.model().successful_fallback && settled != selection => {
                        (settled.clone(), true)
                    }
                    _ => return Ok(false),
                }
            }
            _ => return Ok(false),
        };
        let mut settings = resident.settings().clone();
        settings.model = Some(cookie_agent_protocol::SessionModelSettings {
            choice: current.and_then(|model| model.choice),
            selection: moved.0,
            settled_fallback: moved.1,
        });
        self.write_settings_locked(id, (*resident).clone(), settings)
    }

    /// Raises the log of `projection`, which this process owns, to history
    /// format 9 when it is of an older one (section 4.6): writes the
    /// settings its folds derive, with a root's tree grants, and then
    /// appends `history_format_raised`. A crash in between derives them
    /// again at the next open. A log that cannot take records, or is not in
    /// a file yet, is left as it is. Returns the record, which the caller
    /// publishes with [`Self::publish_raised`].
    pub(super) fn raise_history_format(
        &self,
        id: SessionId,
        projection: &mut SessionProjection,
        capability: &crate::ownership::WriteCapability,
    ) -> Result<Option<Arc<StoredEvent>>, SessionError> {
        let log = Arc::clone(&projection.log);
        if log.history_format() >= Some(HISTORY_FORMAT)
            || log.is_render_only()
            || !log.is_persisted()
        {
            return Ok(None);
        }
        let Some(directory) = log.path().parent() else {
            return Ok(None);
        };
        let mut settings = projection.settings().clone();
        if matches!(projection.meta.origin, SessionOrigin::Root) {
            // The tree's grants, whichever member's log recorded them.
            for grant in self.loaded_tree_grants() {
                if grant.root_session_id == id
                    && !settings
                        .tree_grants
                        .iter()
                        .any(|known| known.grant_id == grant.grant_id)
                {
                    settings.tree_grants.push(grant);
                }
            }
        }
        // The derived revisions start at the log's overlay epoch, which stays.
        settings.revision += 1;
        write(directory, &settings)?;
        let origin =
            EventOrigin::new("engine:history-format").expect("static event origin is valid");
        let (envelope, commit) = log.write_owned(
            capability,
            None,
            origin,
            EventPayload::HistoryFormatRaised {
                history_format: HISTORY_FORMAT,
            },
        )?;
        if let Some(commit) = commit {
            log.sync_through(commit)?;
        }
        if matches!(
            projection.observe(&envelope, FoldStep::Append),
            Observed::NeedsRefold
        ) {
            *projection = refold(Arc::clone(&log), Some(projection))?;
        }
        projection.meta.last_event_seq = envelope.seq;
        projection.set_settings(settings);
        self.refresh_meta_cache(id, &projection.meta, &log)?;
        Ok(Some(envelope))
    }

    /// Publishes the record [`Self::raise_history_format`] appended, after
    /// what `id` published before it.
    pub(super) fn publish_raised(
        &self,
        id: SessionId,
        raised: Option<Arc<StoredEvent>>,
        meta: &super::SessionMeta,
    ) {
        if let Some(event) = raised {
            self.queue_publication(
                id,
                Pending::Event {
                    event,
                    commit: None,
                    upserted: Some(meta.clone()),
                    approvals_of: None,
                    needs_you_changed: false,
                },
            );
        }
    }
}
