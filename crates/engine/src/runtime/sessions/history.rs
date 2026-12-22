use cookie_agent_protocol::{EventPayload, RunId, SessionId, StoredEvent};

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
        let binding = &recorded_binding(&projection, run)?;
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

/// The binding the log recorded for the model `run` tried last. The history
/// views show what the log holds, whatever the registry has now.
fn recorded_binding(
    projection: &crate::session::SessionProjection,
    run: RunId,
) -> Result<cookie_agent_protocol::FrozenModelBinding, EngineError> {
    let log = &projection.log;
    let index = active_fallback_index(projection, run)?;
    let binding =
        |agent: &cookie_agent_protocol::AgentSnapshot| agent.selected_suffix().get(index).cloned();
    // The projection holds the run's snapshot, unless the run started after
    // it was taken or is older than the ended runs a windowed log keeps.
    let binding = match projection.runs.get(&run) {
        Some(projected) => Some(binding(&projected.agent)),
        None => {
            let of = |event: &StoredEvent| match &event.payload {
                EventPayload::RunStarted { agent, .. } if event.run_id == Some(run) => {
                    Some(agent.as_deref().and_then(binding))
                }
                _ => None,
            };
            match log.state().run_started(run) {
                Some(started) => of(started),
                None => log.history()?.find_map_ok(of)?,
            }
        }
    }
    .ok_or(EngineError::MissingRun(run))?
    .ok_or(EngineError::NoRunnableModel)?;
    crate::policy::decode_binding(&binding)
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
