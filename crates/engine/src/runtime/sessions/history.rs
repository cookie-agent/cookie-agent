use cookie_agent_protocol::{EventPayload, RunId, SessionId};

use crate::model_history;
use crate::runtime::{Engine, EngineError};

/// Selects the history projection returned by [`Engine::get_history`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EngineHistoryView {
    /// History turns assembled after the latest checkpoint, as for a normal model request.
    ///
    /// Native provider context and replay-decision metadata are not history turns and are omitted
    /// from this projection.
    #[default]
    Assembled,
    /// Replayable history turns from the start of the visible event log, without checkpoint
    /// truncation.
    Full,
}

impl Engine {
    /// Returns a live history projection for the given session.
    ///
    /// Callable by anything holding an engine reference. The result reflects state at query time
    /// and may include events appended after the current model request started, such as earlier
    /// tool results from the same in-flight turn. Tool providers needing history should retain an
    /// [`Engine`] handle, following the delegate-provider pattern; the engine is deliberately not
    /// injected into every tool context.
    pub async fn get_history(
        &self,
        session: SessionId,
        view: EngineHistoryView,
    ) -> Result<Vec<oven_sdk::HistoryTurn>, EngineError> {
        self.project_history(session, view, true)
    }

    /// A child inherits the parent's conversation, not the parent's scoped
    /// instruction deliveries. Those belong to the parent model's context:
    /// a child's attachment, permissions and retained body can all differ.
    pub(in crate::runtime) fn history_for_delegation(
        &self,
        session: SessionId,
    ) -> Result<Vec<oven_sdk::HistoryTurn>, EngineError> {
        self.project_history(session, EngineHistoryView::Assembled, false)
    }

    fn project_history(
        &self,
        session: SessionId,
        view: EngineHistoryView,
        include_scoped_instructions: bool,
    ) -> Result<Vec<oven_sdk::HistoryTurn>, EngineError> {
        let projection = self.inner.store.get(session)?;
        let log = &projection.log;
        let run = log
            .state()
            .latest_run_started()
            .and_then(|started| started.run_id)
            .ok_or(EngineError::NoRunnableModel)?;
        let binding = &self.history_binding(&projection, run)?;
        let composed_prompt = self.run_agent_prompt(session, run)?;
        match view {
            EngineHistoryView::Assembled => {
                let events = log.model_context_events()?;
                #[cfg(test)]
                self.assert_assembles_as_whole(&events, binding, &composed_prompt);
                let filtered;
                let events = if include_scoped_instructions {
                    events.as_slice()
                } else {
                    filtered = events
                        .iter()
                        .filter(|event| {
                            !matches!(event.payload, EventPayload::ScopedAgentMdLoaded { .. })
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    &filtered
                };
                Ok(model_history::assemble_model_context(
                    events,
                    &self.inner.artifacts,
                    binding,
                    &composed_prompt,
                )?
                .history)
            }
            // Everything the session recorded, which its answer holds too.
            EngineHistoryView::Full => Ok(model_history::assemble_full_history(
                &log.history()?.collect::<Result<Vec<_>, _>>()?,
                &self.inner.artifacts,
                binding,
                &composed_prompt,
            )?),
        }
    }
}

impl Engine {
    /// The binding of the model `run` tried last. A run of history format 8
    /// and older recorded it, and the history views show what the log
    /// holds, whatever the registry has now; a run of format 9 records
    /// none, so its model is bound against the registry now, as
    /// [`Engine::resolved_run_policy`] binds it
    /// (`docs/site/specs/session-setup.md` section 6.2).
    fn history_binding(
        &self,
        projection: &crate::session::SessionProjection,
        run: RunId,
    ) -> Result<cookie_agent_protocol::FrozenModelBinding, EngineError> {
        // The projection holds the run's snapshot, unless the run started
        // after it was taken; the log's state holds the latest run's start.
        let frozen = match projection.runs.get(&run) {
            Some(projected) => projected.agent.clone(),
            None => match log_run_started(projection, run)? {
                EventPayload::RunStarted { agent, .. } => agent.clone().map(std::sync::Arc::from),
                _ => None,
            },
        };
        // A run of history format 9 records no binding: its model as the
        // registry binds it now, whether or not its agent still exists.
        let Some(agent) = frozen else {
            let selection = crate::runtime::titles::run_selection(projection, run)?;
            let model = self
                .run_model_now(projection, run, &selection)?
                .ok_or(EngineError::NoRunnableModel)?;
            let runtime = self.current_runtime();
            return crate::model_snapshots::binding_for_selection(
                &runtime.current_manifest,
                &runtime.models,
                &model,
            );
        };
        let index = active_fallback_index(projection, run)?;
        let binding = agent
            .selected_suffix()
            .get(index)
            .cloned()
            .ok_or(EngineError::NoRunnableModel)?;
        crate::policy::decode_binding(&binding)
    }
}

/// The latest run's start, which the log's state holds.
fn log_run_started(
    projection: &crate::session::SessionProjection,
    run: RunId,
) -> Result<EventPayload, EngineError> {
    projection
        .log
        .state()
        .run_started(run)
        .map(|started| started.payload.clone())
        .ok_or(EngineError::MissingRun(run))
}

/// The fallback `run` is on: its latest attempt or fallback, as the
/// projection's runs hold it. A run missing from them takes a pass from its
/// start when it is the latest, from creation otherwise.
fn active_fallback_index(
    projection: &crate::session::SessionProjection,
    run: RunId,
) -> Result<usize, crate::events::EventLogError> {
    if let Some(projected) = projection.runs.get(&run) {
        return Ok(projected.fallback_index as usize);
    }
    let log = &projection.log;
    match log.state().latest_fallback() {
        None => Ok(0),
        Some((latest, index)) if latest == run => Ok(index),
        Some(_) => Ok(log
            .history_for_run(Some(run))
            .last_map_ok(|event| {
                if event.run_id != Some(run) {
                    return None;
                }
                match &event.payload {
                    EventPayload::ModelAttemptStarted { fallback_index, .. } => {
                        Some(*fallback_index as usize)
                    }
                    EventPayload::ModelFallback {
                        to_fallback_index, ..
                    } => Some(*to_fallback_index as usize),
                    _ => None,
                }
            })?
            .unwrap_or(0)),
    }
}
