use cookie_agent_protocol::{
    InternalAgentKind, RunId, SessionId, SessionOrigin, SessionTitle, SessionTitleChange,
    StoredEvent,
};
use tokio_util::sync::CancellationToken;

use super::{
    Engine, EngineError, Event, FrozenInternalAgentPolicy, InternalAgentExecution,
    InternalAgentHistoryInput,
    helpers::truncate_utf8,
    internal_agents::{expand_internal_prompt, internal_text_history},
};
use crate::policy::{self, FrozenRunPolicy};

impl Engine {
    /// `run`'s setup when the run is not live
    /// (`docs/site/specs/session-setup.md` section 6.2): the agent of its
    /// selection as the registry has it now, with that agent's current
    /// permissions and internal agents, running first the model of the run's
    /// last attempt, else the session's current model. A model that is gone
    /// is repaired as a run of the session repairs it; an agent that is gone
    /// fails with [`EngineError::AgentMissing`] (section 7).
    pub(crate) fn resolved_run_policy(
        &self,
        projection: &crate::session::SessionProjection,
        run: RunId,
    ) -> Result<FrozenRunPolicy, EngineError> {
        let mut selection = run_selection(projection, run)?;
        if let Some(model) = self.run_model_now(projection, run, &selection)? {
            selection.model = model;
        }
        let memory = self.memory_variables(projection.meta.session_id);
        let (mut policy, _) = match &projection.meta.origin {
            SessionOrigin::Root => self.freeze_root_selection(&selection, true, None, &memory)?,
            SessionOrigin::Delegated { .. } => self.freeze_delegated_selection(
                projection,
                &selection,
                None,
                policy::ResultLimits::from_config(&self.inner.config.load().runtime),
                &memory,
            )?,
        };
        policy.internal_agents = self.freeze_internal_agent_definitions(&policy)?;
        Ok(policy)
    }

    /// The model `run`'s setup runs first now: the model of its last
    /// attempt, else the session's current model for the run's agent, when
    /// it is live.
    pub(crate) fn run_model_now(
        &self,
        projection: &crate::session::SessionProjection,
        run: RunId,
        selection: &cookie_agent_protocol::RunSelection,
    ) -> Result<Option<cookie_agent_protocol::ModelSelection>, EngineError> {
        let runtime = self.current_runtime();
        let current = projection
            .settings()
            .model
            .as_ref()
            .map(|model| &model.selection)
            .filter(|current| current.agent == selection.agent)
            .map(|current| current.model.clone());
        Ok(last_attempt_model(projection, run)?
            .into_iter()
            .chain(current)
            .find_map(|model| policy::live_model_selection(&runtime, &model)))
    }

    pub(super) async fn maybe_generate_session_title(
        &self,
        session: SessionId,
        run: RunId,
        input_through_seq: u64,
        cancellation: &CancellationToken,
        internal_policy: &FrozenInternalAgentPolicy,
    ) -> Result<(), EngineError> {
        let policy = &self.inner.config.load().runtime.session_title;
        if !policy.generate_on_first_turn {
            return Ok(());
        }
        let projection = self.inner.store.get(session)?;
        if matches!(projection.meta.origin, SessionOrigin::Delegated { .. })
            || !projection.automatic_title_eligible
        {
            return Ok(());
        }
        let state = projection.log.state();
        let text = |event: &cookie_agent_protocol::StoredEvent| match &event.payload {
            Event::UserInputSubmitted { content, .. } => content.as_plain_text().into_owned(),
            _ => String::new(),
        };
        let opening = state.opening_inputs();
        let held = opening.len() < crate::events::state::OPENING_INPUTS
            || policy.max_input_messages <= opening.len();
        let (inputs, input) = match state.first_input_of_run(run) {
            // Until a title commits this comes around every turn, so it reads
            // the fold. Asked of an older run, or for more than it keeps, it
            // takes a pass.
            Some(first) if held => (
                opening
                    .iter()
                    .filter(|event| event.seq <= input_through_seq)
                    .take(policy.max_input_messages)
                    .map(|event| text(event))
                    .collect::<Vec<_>>(),
                first.map(|event| text(event)),
            ),
            _ => {
                // The session's opening messages, and the first of the run: a
                // pass that stops once it has them.
                let mut inputs = Vec::new();
                let mut input = None;
                for event in projection.log.history()? {
                    let event = event?;
                    let through = event.seq >= input_through_seq;
                    if matches!(event.payload, Event::UserInputSubmitted { .. }) {
                        if event.seq <= input_through_seq
                            && inputs.len() < policy.max_input_messages
                        {
                            inputs.push(text(&event));
                        }
                        if input.is_none() && event.run_id == Some(run) {
                            input = Some(text(&event));
                        }
                    }
                    if input.is_some() && (through || inputs.len() >= policy.max_input_messages) {
                        break;
                    }
                }
                (inputs, input)
            }
        };
        let mut inputs = inputs;
        // A cron job's or a webhook's session opens with the job's message,
        // which is no submitted input.
        if (projection.meta.cron.is_some() || projection.meta.webhook.is_some())
            && let Some(message) = job_message(&projection, input_through_seq)?
        {
            inputs.insert(0, message);
        }
        let input = input.unwrap_or_default();
        let prompt = title_prompt(inputs.iter().map(String::as_str), policy.max_input_messages);
        let generated = self
            .run_internal_history_agent(
                session,
                Some(run),
                InternalAgentKind::SessionTitle,
                internal_policy,
                InternalAgentHistoryInput {
                    accept_permission_rule: false,
                    history: internal_text_history(
                        // The official `title` document's body is the
                        // whole prompt; the output contract stays in the
                        // request itself.
                        expand_internal_prompt(internal_policy, ""),
                        prompt.clone(),
                    ),
                    summary_source: prompt,
                    tools: Vec::new(),
                    reject_non_text: false,
                    accept: None,
                    stop_on_context_length: false,
                },
                InternalAgentExecution {
                    cancellation,
                    actor_direct: false,
                },
            )
            .await;
        let commit = match generated {
            Ok(result) => validate_generated_title(&result.text, policy.max_chars)
                .map(|title| SessionTitleChange::InternalAgentSet {
                    title,
                    invocation_id: result.invocation_id,
                })
                .or_else(|| {
                    policy
                        .fallback_to_input_excerpt
                        .then(|| fallback_title(&input, policy.max_chars))
                        .flatten()
                        .map(|title| SessionTitleChange::FallbackSet { title })
                }),
            Err(_) => policy
                .fallback_to_input_excerpt
                .then(|| fallback_title(&input, policy.max_chars))
                .flatten()
                .map(|title| SessionTitleChange::FallbackSet { title }),
        };
        if let Some(commit) = commit {
            self.append(
                session,
                Some(run),
                super::event_origin("engine:session-title"),
                Event::SessionTitleCommitted {
                    input_through_seq,
                    change: commit,
                },
            )
            .await?;
        }
        Ok(())
    }

    pub(super) async fn generate_title_after_reset(
        &self,
        session: SessionId,
    ) -> Result<(), EngineError> {
        let projection = self.inner.store.get(session)?;
        if matches!(projection.meta.origin, SessionOrigin::Delegated { .. })
            || !projection.automatic_title_eligible
        {
            return Ok(());
        }
        let Some((run, input_through_seq)) = projection.log.state().latest_turn() else {
            return Ok(());
        };
        // A session whose agent is gone gets no automatic title (section 7).
        let resolved = match self.resolved_run_policy(&projection, run) {
            Err(EngineError::AgentMissing(_)) => return Ok(()),
            resolved => resolved?,
        };
        let internal = self.internal_agent_policy(
            InternalAgentKind::SessionTitle,
            &resolved,
            resolved.selected_suffix.first(),
        )?;
        self.maybe_generate_session_title(
            session,
            run,
            input_through_seq,
            &CancellationToken::new(),
            &internal,
        )
        .await
    }
}

/// The first message a producer sent the session: a pass that stops at it,
/// near the log's start in a session a job created.
fn job_message(
    projection: &crate::session::SessionProjection,
    through_seq: u64,
) -> Result<Option<String>, EngineError> {
    for event in projection.log.history()? {
        let event = event?;
        if event.seq > through_seq {
            break;
        }
        if let Event::ProducerMessageAccepted { body, .. } = &event.payload {
            return Ok(Some(body.as_plain_text().into_owned()));
        }
    }
    Ok(None)
}

fn title_prompt<'a>(
    inputs: impl IntoIterator<Item = &'a str>,
    max_input_messages: usize,
) -> String {
    let inputs = inputs
        .into_iter()
        .take(max_input_messages)
        .enumerate()
        .map(|(index, input)| {
            format!(
                "User message {}: {}",
                index + 1,
                truncate_utf8(input, 8 * 1024)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Return only a short plain-text session title for these opening user messages. No quotes, markup, or explanation.\n{inputs}"
    )
}

/// The selection `run` started with, by its `run_started`.
pub(crate) fn run_selection(
    projection: &crate::session::SessionProjection,
    run: RunId,
) -> Result<cookie_agent_protocol::RunSelection, EngineError> {
    if let Some(projected) = projection.runs.get(&run) {
        return Ok(projected.selection.clone());
    }
    // A run that started after the projection was taken, or one older than
    // the ended runs a windowed log's projection keeps.
    let log = &projection.log;
    let selection_of = |event: &StoredEvent| match &event.payload {
        Event::RunStarted { selection, .. } if event.run_id == Some(run) => Some(selection.clone()),
        _ => None,
    };
    match log.state().run_started(run) {
        Some(started) => selection_of(started),
        None => log.history()?.find_map_ok(selection_of)?,
    }
    .ok_or(EngineError::MissingRun(run))
}

/// The model of `run`'s last attempt, if it made one, as the projection's
/// runs hold it. A run missing from them (one that started after the
/// projection was taken, or one older than the ended runs an ACP agent's
/// window keeps) takes a pass from its start when it is the latest, from
/// creation otherwise.
fn last_attempt_model(
    projection: &crate::session::SessionProjection,
    run: RunId,
) -> Result<Option<cookie_agent_protocol::ModelSelection>, EngineError> {
    if let Some(projected) = projection.runs.get(&run) {
        return Ok(projected.last_attempt.clone());
    }
    let log = &projection.log;
    if let Some(model) = log.state().last_attempt_model(run) {
        return Ok(Some(model.selection.clone()));
    }
    Ok(log
        .history_for_run(Some(run))
        .last_map_ok(|event| match &event.payload {
            Event::ModelAttemptStarted { resolved_model, .. } if event.run_id == Some(run) => {
                Some(resolved_model.selection.clone())
            }
            _ => None,
        })?)
}

/// The agent `run` ran, by its `run_started`.
pub(crate) fn latest_run_agent(
    projection: &crate::session::SessionProjection,
    run: RunId,
) -> Option<cookie_agent_protocol::AgentId> {
    run_selection(projection, run)
        .ok()
        .map(|selection| selection.agent)
}

pub(super) fn validate_generated_title(value: &str, max_chars: usize) -> Option<SessionTitle> {
    let value = value
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .trim_matches(['"', '\'', '`'])
        .trim();
    if value.is_empty() {
        return None;
    }
    let bounded = value.chars().take(max_chars).collect::<String>();
    SessionTitle::new(bounded).ok()
}

pub(super) fn fallback_title(input: &str, max_chars: usize) -> Option<SessionTitle> {
    let normalized = input.split_whitespace().collect::<Vec<_>>().join(" ");
    let bounded = normalized.chars().take(max_chars).collect::<String>();
    SessionTitle::new(bounded).ok()
}

pub(super) fn delegated_title(
    description: &str,
    max_chars: usize,
) -> Result<SessionTitle, EngineError> {
    if description.chars().any(char::is_control) {
        return Err(EngineError::ToolFailed(
            "delegate description must be a nonblank control-free session title".into(),
        ));
    }
    let bounded = description.chars().take(max_chars).collect::<String>();
    SessionTitle::new(bounded).map_err(|_| {
        EngineError::ToolFailed(
            "delegate description must be a nonblank control-free session title".into(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{delegated_title, title_prompt, validate_generated_title};

    #[test]
    fn validate_generated_title_skips_leading_blank_lines_and_strips_quotes() {
        assert_eq!(
            validate_generated_title("\n\nPineapple Instruction", 80)
                .expect("leading blank lines")
                .as_str(),
            "Pineapple Instruction"
        );
        assert_eq!(
            validate_generated_title("  \n  \"Quoted Title\"  ", 80)
                .expect("quoted title after blanks")
                .as_str(),
            "Quoted Title"
        );
        assert_eq!(
            validate_generated_title("First line\nignored second line", 80)
                .expect("first content line wins")
                .as_str(),
            "First line"
        );
        assert!(validate_generated_title("\n\n  \n", 80).is_none());
        assert!(validate_generated_title("\"\"", 80).is_none());
    }

    #[test]
    fn title_prompt_limits_opening_user_messages() {
        let prompt = title_prompt(
            [
                "first user message",
                "second user message",
                "excluded user message",
            ],
            2,
        );
        assert!(prompt.contains("first user message"));
        assert!(prompt.contains("second user message"));
        assert!(!prompt.contains("excluded user message"));
    }

    #[test]
    fn delegated_title_preserves_text_truncates_by_chars_and_rejects_controls() {
        let title = delegated_title("  Direct title  ", 80).expect("delegated title");
        assert_eq!(title.as_str(), "  Direct title  ");
        assert_eq!(
            delegated_title("éééé", 3)
                .expect("truncated delegated title")
                .as_str(),
            "ééé"
        );
        assert!(delegated_title("invalid\ntitle", 80).is_err());
        assert!(delegated_title("valid prefix\n", 5).is_err());
    }
}
