//! A deleted agent (`docs/site/specs/session-setup.md` section 7). A root
//! session whose agent no longer exists starts no run: its input waits in
//! its queue until an agent is picked or the agent comes back. Whether its
//! agent is gone is derived on load and on registry changes, never recorded.

use std::sync::Arc;

use cookie_agent_protocol::{AgentId, EventOrigin, SessionId, SessionOrigin};

use super::Engine;

impl Engine {
    /// The agent `projection` names that no longer exists for it
    /// ([`crate::policy::root_agent_gone`]). A missing preset is not this.
    pub(in crate::runtime) fn missing_agent(
        &self,
        projection: &crate::session::SessionProjection,
    ) -> Option<AgentId> {
        if !matches!(projection.meta.origin, SessionOrigin::Root) {
            return None;
        }
        let selection = projection
            .settings()
            .model
            .as_ref()
            .map_or(&projection.meta.creation_selection, |model| {
                &model.selection
            });
        self.root_agent_gone(selection)
            .then(|| selection.agent.clone())
    }

    /// Whether the agent of a root's `selection` no longer exists now. A
    /// missing preset is not this.
    pub(in crate::runtime) fn root_agent_gone(
        &self,
        selection: &cookie_agent_protocol::RunSelection,
    ) -> bool {
        self.current_runtime()
            .agents_for_preset(selection.preset.as_deref())
            .is_ok_and(|agents| crate::policy::root_agent_gone(&agents, &selection.agent))
    }

    /// Records whether `projection`'s agent is gone, telling clients when
    /// that changed. Whether it was gone and no longer is.
    fn refresh_agent_missing_of(&self, projection: &crate::session::SessionProjection) -> bool {
        let session = projection.meta.session_id;
        let was = self.inner.store.agent_missing(session).is_some();
        let missing = self.missing_agent(projection);
        let returned = was && missing.is_none();
        if self.inner.store.record_agent_missing(session, missing) {
            self.inner.store.announce_live_waiting(session);
        }
        returned
    }

    /// The agent `session` names that is gone now, recorded as it is read,
    /// for what must not wait for the next load or registry change.
    pub(in crate::runtime) fn agent_missing_now(&self, session: SessionId) -> Option<AgentId> {
        self.refresh_agent_missing(session);
        self.inner.store.agent_missing(session)
    }

    /// [`Self::refresh_agent_missing_of`] for a loaded session.
    pub(in crate::runtime) fn refresh_agent_missing(&self, session: SessionId) -> bool {
        self.inner
            .store
            .get(session)
            .is_ok_and(|projection| self.refresh_agent_missing_of(&projection))
    }

    /// After a registry change: checks every loaded session again, and goes
    /// on with each whose agent came back. That is no user action, so the
    /// hold it had before applies as it does today: what a restart carried
    /// waits for its resume, and any other queue runs.
    pub(crate) fn refresh_agents_missing(&self) {
        let returned = self
            .inner
            .store
            .all()
            .iter()
            .filter(|projection| self.refresh_agent_missing_of(projection))
            .map(|projection| projection.meta.session_id)
            .collect::<Vec<_>>();
        for session in returned {
            self.spawn_go_on(session, None);
        }
    }

    /// Goes on with `session` once its agent is back, or another was picked
    /// by `picked_by`: starts its queue's head, and lets what waits start a
    /// run. A pick is the user's action, so it also resumes a restart's
    /// hold, as Resume does, when the restart carried input over: the run
    /// that starts takes it all at once.
    pub(in crate::runtime) fn spawn_go_on(
        &self,
        session: SessionId,
        picked_by: Option<EventOrigin>,
    ) {
        let Some(handle) = self
            .inner
            .runtime
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
        else {
            return;
        };
        let weak = Arc::downgrade(&self.inner);
        handle.spawn(async move {
            let Some(inner) = weak.upgrade() else {
                return;
            };
            let engine = Engine { inner };
            if let Some(origin) = picked_by
                && engine.inner.store.log(session).is_ok_and(|log| {
                    !super::messaging::producers::carried_inputs(&log.state()).is_empty()
                })
            {
                let _ = engine.resume_held_session(session, origin).await;
            }
            engine.drain_queued_input(session).await;
            let _ = engine.reconcile_producers(session).await;
        });
    }
}
