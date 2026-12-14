//! Owner-only writes of child recovery summaries. The cache is optional: a
//! changed log, a partial write, or an unsuccessful cache replacement is a miss.

use std::path::Path;

use cookie_agent_protocol::{SessionId, SessionOrigin};

use super::child_recovery::{self, Prepared, Stamp};
use super::{SavedChild, SessionLocation, SessionProjection, SessionStore, TreeOwnership};

/// A summary from a full harvest that may have preceded tree ownership. Keep
/// the proof taken around the read, not the parsed log; acquiring the lock
/// later does not retroactively make the read current.
#[derive(Debug)]
pub(super) struct Candidate {
    id: SessionId,
    stamp: Stamp,
    prepared: Prepared,
}

impl Candidate {
    pub(super) fn encoded_len(&self) -> usize {
        self.prepared.len()
    }
}

/// The expected stamp was taken before the parse (or, for a resident log,
/// before capture under its mutation slot). A successful append writes to the
/// file before advancing the line index; buffered sessions, unknown layouts,
/// and incomplete tails cannot satisfy this proof. No new sync is needed.
pub(super) fn capture(projection: &SessionProjection, expected: Stamp) -> Option<Candidate> {
    let log = &projection.log;
    if !log.is_persisted()
        || projection.meta.last_event_seq != log.physical_tip_seq()
        || log.indexed_file_len() != Some(expected.len())
    {
        return None;
    }
    let child = SavedChild::capture(projection)?;
    if child_recovery::stamp(log.path()).as_ref() != Some(&expected) {
        return None;
    }
    let id = projection.meta.session_id;
    let prepared = child_recovery::prepare(id, &expected, child)?;
    Some(Candidate {
        id,
        stamp: expected,
        prepared,
    })
}

impl SessionStore {
    /// Unlike `holds_tree`, this excludes roots that have not yet published an
    /// actual lock as well as uncommitted first adoptions.
    fn owns_child_recovery_tree(&self, root: SessionId) -> bool {
        let ownership = self
            .ownership
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        matches!(
            ownership.trees.get(&root),
            Some(TreeOwnership::Owned { .. })
        )
    }

    /// Installs candidates with the verified tree fold, under exclusive mutation.
    /// In particular this never writes on a browse or a read-only harvest.
    pub(super) fn remember_child_recovery(&self, root: SessionId, candidates: Vec<Candidate>) {
        self.trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(root)
            .or_default()
            .pending_child_recovery = candidates;
    }

    /// Called at a write open with the exclusive mutation guard held, after
    /// ownership is committed. A mismatched stamp is discarded, never repaired
    /// by reading the log solely to populate the cache.
    /// Whether `root`'s tree has recovery caches waiting for
    /// [`Self::backfill_child_recovery`], which runs under the exclusive lock.
    pub(super) fn child_recovery_backfill_pending(&self, root: SessionId) -> bool {
        self.trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&root)
            .is_some_and(|tree| !tree.pending_child_recovery.is_empty())
    }

    pub(super) fn backfill_child_recovery(&self, root: SessionId) {
        if !self.owns_child_recovery_tree(root) {
            return;
        }
        let candidates = self
            .trees
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_mut(&root)
            .map(|tree| std::mem::take(&mut tree.pending_child_recovery))
            .unwrap_or_default();
        for Candidate {
            id,
            stamp,
            prepared,
        } in candidates
        {
            let log = self
                .path_for(SessionLocation::Child { root }, id)
                .join(super::EVENTS_FILE);
            if child_recovery::stamp(&log).as_ref() == Some(&stamp)
                && child_recovery::load(&log, id, &stamp).is_none()
            {
                let _ = child_recovery::save_prepared(&log, &stamp, &prepared);
            }
        }
    }

    /// Writes from the current projection under its session slot (or the
    /// exclusive mutation guard), which prevents local appends, reverts and
    /// ownership release from crossing the capture or replacement.
    pub(super) fn refresh_child_recovery(&self, projection: &SessionProjection) {
        let Some((id, path)) = self.child_recovery_log(projection) else {
            return;
        };
        let Some(expected) = child_recovery::stamp(path) else {
            return;
        };
        self.refresh_child_recovery_at(projection, id, path, expected);
    }

    /// Like `refresh_child_recovery`, but this is a cold open whose stamp was
    /// taken before the parse, outside the slot. Do not use a stamp sampled
    /// only after installing the projection.
    pub(super) fn refresh_reopened_child_recovery(
        &self,
        projection: &SessionProjection,
        expected: Stamp,
    ) {
        if let Some((id, path)) = self.child_recovery_log(projection) {
            self.refresh_child_recovery_at(projection, id, path, expected);
        }
    }

    fn refresh_child_recovery_at(
        &self,
        projection: &SessionProjection,
        id: SessionId,
        path: &Path,
        expected: Stamp,
    ) {
        if child_recovery::load(path, id, &expected).is_none()
            && let Some(Candidate {
                stamp, prepared, ..
            }) = capture(projection, expected)
        {
            let _ = child_recovery::save_prepared(path, &stamp, &prepared);
        }
    }

    fn child_recovery_log<'a>(
        &self,
        projection: &'a SessionProjection,
    ) -> Option<(SessionId, &'a Path)> {
        let id = projection.meta.session_id;
        let SessionOrigin::Delegated {
            root_session_id: root,
            ..
        } = projection.meta.origin
        else {
            return None;
        };
        (projection.log.is_persisted()
            && super::is_terminal_status(projection.status)
            && self.cached_location(id) == Some(SessionLocation::Child { root })
            && self.owns_child_recovery_tree(root))
        .then(|| (id, projection.log.path()))
    }
}
