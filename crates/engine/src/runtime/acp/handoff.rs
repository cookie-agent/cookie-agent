//! A summary of the session for an ACP agent that takes it over from other
//! agents (`docs/site/specs/agent-switch-handoff.md`). A native model reads
//! the session's log; an ACP agent reads only its own conversation. So when
//! the latest turns were another agent's, the incoming agent starts a new
//! ACP session from a checkpoint that summarizes the whole session.

use std::sync::Arc;

use cookie_agent_protocol::{
    AcpSessionStart, AgentId, CheckpointReason, ContextCheckpoint, ContextCheckpointBoundaries,
    ContextCheckpointBudgets, ContextCheckpointCommit, EventPayload as Event, HandoffFallback,
    HandoffSummarizer, InternalAgentBackend, InternalAgentFailure, InternalAgentKind,
    InternalAgentOutcome, InternalSummaryCheckpoint, Open, RunId, SafeInternalAgentCall,
    SafeInternalAgentResult, Sha256Digest, StoredEvent, SummaryByteLimit,
};
use serde_json::Value;

use super::super::{ActiveRun, Engine, EngineError, event_origin};
use super::process::SessionEvent;
use super::wire;
use crate::runtime::compaction::{CompactionInput, HandoffCompaction, active_compaction_binding};
use crate::runtime::helpers::{safe_code, safe_display, safe_error};

/// How long the outgoing agent has to summarize the session (section 6.3).
const AGENT_SUMMARY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// A context window to record for an agent that reported none.
const UNKNOWN_CONTEXT_TOKENS: u64 = 200_000;

/// Why the outgoing agent gave no summary, with what to tell the user; `None`
/// when the run was cancelled meanwhile.
type NoAgentSummary = Option<(HandoffFallback, String)>;

/// What a run of an ACP agent takes from the agents before it (section 4).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Handoff {
    /// The agent's own conversation holds the session, or nothing came
    /// before it.
    None,
    /// The checkpoint at `checkpoint_seq` summarizes the whole session, and
    /// nothing came since: its summary is all the agent needs.
    Summary { checkpoint_seq: u64 },
    /// What came since the latest checkpoint is summarized first. `outgoing`
    /// is the run of the latest turn, or of the checkpoint when no turn came
    /// since it.
    Compact { outgoing: Option<RunId> },
}

/// What the agent `agent`'s next run takes from the agents before it, by the
/// log's index alone, so a normal turn reads nothing of the log: the latest
/// turn decides. The agent's own goes on, and so does a session the agent
/// started since from a summary; another agent's (a native model's, or
/// another ACP agent's) hands off. Only when a checkpoint comes after the
/// latest turn are the records read ([`handoff_by_events`]).
pub(crate) fn handoff_by_log(
    log: &crate::events::EventLog,
    agent: &AgentId,
) -> Result<Handoff, EngineError> {
    let own = cookie_agent_protocol::acp_model_selection(agent).model;
    let state = log.state();
    let seeded = state
        .acp_agent(agent)
        .and_then(|known| known.record.seeded_by_checkpoint);
    let checkpoint = log.latest_checkpoint_seq();
    match log.latest_turn_model() {
        Some((_, model)) if model == own => Ok(Handoff::None),
        Some((turn, _)) if seeded.is_some_and(|seeded| seeded > turn) => Ok(Handoff::None),
        Some((turn, _)) if checkpoint < turn => Ok(Handoff::Compact {
            outgoing: state.latest_turn().map(|(run, _)| run),
        }),
        None if checkpoint == 0 => Ok(Handoff::None),
        _ => Ok(handoff_by_events(&log.model_context_events()?, agent)),
    }
}

/// [`handoff_by_log`] by `events`, the session's model context, read back
/// from the latest record: a checkpoint that summarizes everything, with no
/// turn since, is handed over as it is, and one that keeps recent messages is
/// summarized again.
pub(crate) fn handoff_by_events(events: &[Arc<StoredEvent>], agent: &AgentId) -> Handoff {
    let own = cookie_agent_protocol::acp_model_selection(agent).model;
    for event in events.iter().rev() {
        match &event.payload {
            Event::ModelTurnCommitted { resolved_model, .. } => {
                return if resolved_model.selection.model == own {
                    Handoff::None
                } else {
                    Handoff::Compact {
                        outgoing: event.run_id,
                    }
                };
            }
            // A session started from a summary holds what came before it;
            // one resumed or started without one (to set an option, say)
            // holds only the agent's own turns.
            Event::AcpSessionStarted { record }
                if &record.agent == agent && record.seeded_by_checkpoint.is_some() =>
            {
                return Handoff::None;
            }
            Event::ContextCheckpointCommitted { commit } => {
                return match &commit.checkpoint {
                    ContextCheckpoint::InternalSummary { .. }
                        if commit.boundaries.recent_from_seq.is_none() =>
                    {
                        Handoff::Summary {
                            checkpoint_seq: event.seq,
                        }
                    }
                    _ => Handoff::Compact {
                        outgoing: event.run_id,
                    },
                };
            }
            _ => {}
        }
    }
    Handoff::None
}

/// The summary a new ACP session starts from, and the checkpoint it comes
/// from.
#[derive(Clone, Debug)]
pub(crate) struct Seed {
    pub(crate) summary: String,
    pub(crate) checkpoint_seq: u64,
}

impl Seed {
    /// The block the agent's first prompt carries ahead of the input
    /// (section 7).
    pub(crate) fn block(&self) -> String {
        format!(
            "<session_summary>\nThis session ran earlier with other agents. What follows is a \
             summary of it up to now, written for you to continue from.\n\n{}\n</session_summary>",
            self.summary.trim()
        )
    }
}

/// The summary of the latest summary checkpoint in `events`, at or after
/// `at_least`.
pub(crate) fn latest_seed(events: &[Arc<StoredEvent>], at_least: u64) -> Option<Seed> {
    events.iter().rev().find_map(|event| match &event.payload {
        Event::ContextCheckpointCommitted { commit } if event.seq >= at_least => {
            match &commit.checkpoint {
                ContextCheckpoint::InternalSummary { checkpoint, .. } => Some(Seed {
                    summary: checkpoint.summary().to_owned(),
                    checkpoint_seq: event.seq,
                }),
                ContextCheckpoint::NativeWindow { .. } => None,
            }
        }
        _ => None,
    })
}

/// Whether `model` is an ACP agent's stand-in model.
fn is_acp_model(model: &cookie_agent_protocol::ModelKey) -> bool {
    model.provider_id().as_str() == cookie_agent_protocol::ACP_MODEL_PROVIDER
}

impl Engine {
    /// The summary the ACP agent `agent`'s run `run` starts a new session
    /// from, when the session's latest turns were another agent's (sections
    /// 4 and 5); `None` when the agent goes on in its own conversation. An
    /// error, which fails the run, when no summary can be made (section
    /// 6.5).
    pub(super) async fn acp_handoff(
        &self,
        active: &ActiveRun,
        run: RunId,
        agent: &AgentId,
    ) -> Result<Option<Seed>, EngineError> {
        let log = self.inner.store.log(active.session)?;
        // An agent's own subagent works on what its parent gives it.
        if log.is_acp_subagent() {
            return Ok(None);
        }
        match handoff_by_log(&log, agent)? {
            Handoff::None => Ok(None),
            Handoff::Summary { checkpoint_seq } => {
                Ok(latest_seed(&log.model_context_events()?, checkpoint_seq))
            }
            Handoff::Compact { outgoing } => {
                let before = log.latest_checkpoint_seq();
                let events = log.model_context_events()?;
                // An ACP agent's turns came last: it summarizes them itself,
                // in a fork of its conversation (section 6).
                let mut fallback = None;
                if let Some(from) = outgoing_acp_agent(&log) {
                    match self
                        .agent_summary(active, run, agent, &from, &events, true)
                        .await?
                    {
                        Ok(seed) => return Ok(Some(seed)),
                        Err(None) => return Ok(None),
                        Err(Some((why, detail))) => {
                            self.acp_notice(
                                active.session,
                                Some(run),
                                format!(
                                    "`{from}` could not summarize the session for `{agent}` \
                                     ({detail}), so cookie's compaction agent does."
                                ),
                            )
                            .await;
                            fallback = Some(why);
                        }
                    }
                }
                self.handoff_compaction(active, run, agent, outgoing, &events, fallback)
                    .await?;
                if active.cancellation.is_cancelled() {
                    return Ok(None);
                }
                let events = self
                    .inner
                    .store
                    .log(active.session)?
                    .model_context_events()?;
                match latest_seed(&events, before.saturating_add(1)) {
                    Some(seed) => Ok(Some(seed)),
                    None => Err(EngineError::Acp(format!(
                        "can't hand the session to `{agent}`: {}. Switch back to the agent \
                         before it, or set `utility_model` for a model that can summarize it",
                        compaction_failure(&events, run, before)
                    ))),
                }
            }
        }
    }

    /// Try the outgoing ACP fork once. Unlike a handoff to ACP, do not
    /// fall back to a native compaction call when the outgoing agent cannot
    /// provide the summary.
    pub(in crate::runtime) async fn handoff_to_native(
        &self,
        active: &ActiveRun,
        run: RunId,
        from: &AgentId,
    ) -> Result<(), EngineError> {
        let events = self
            .inner
            .store
            .log(active.session)?
            .model_context_events()?;
        let to = &active.policy.agent.agent;
        match self
            .agent_summary(active, run, to, from, &events, false)
            .await?
        {
            Ok(_) => Ok(()),
            Err(None) => Err(EngineError::Acp("ACP handoff cancelled".into())),
            Err(Some((_, why))) => Err(EngineError::Acp(format!(
                "can't hand the session from `{from}` to `{to}`: {why}; \
                 switch back to `{from}` or try a native model with more context"
            ))),
        }
    }

    /// Summarizes the session for `agent`'s run `run`, keeping no recent
    /// messages (section 5): on the latest native run's model and prompt,
    /// else on the compaction agent's other models and `utility_model`. What
    /// it summarizes ends before the input the run takes.
    async fn handoff_compaction(
        &self,
        active: &ActiveRun,
        run: RunId,
        agent: &AgentId,
        outgoing: Option<RunId>,
        events: &[Arc<StoredEvent>],
        fallback: Option<HandoffFallback>,
    ) -> Result<(), EngineError> {
        let session = active.session;
        let projection = self.inner.store.get(session)?;
        let log = &projection.log;
        let cut = handoff_cut(&log.state(), run);
        let held = Arc::new(
            events
                .iter()
                .filter(|event| event.seq <= cut)
                .cloned()
                .collect::<Vec<_>>(),
        );
        // The latest native turn's run, else the outgoing run when it is a
        // native one: its model summarizes, from its prompt.
        let latest_native = held.iter().rev().find_map(|event| match &event.payload {
            Event::ModelTurnCommitted { resolved_model, .. }
                if !is_acp_model(&resolved_model.selection.model) =>
            {
                event.run_id
            }
            _ => None,
        });
        let mut native = None;
        for candidate in [latest_native, outgoing].into_iter().flatten() {
            let Ok(policy) = self.historical_title_policy(log, candidate) else {
                continue;
            };
            if policy.acp_agent().is_none() {
                native = Some((candidate, policy));
                break;
            }
        }
        let from = outgoing
            .and_then(|outgoing| crate::runtime::titles::latest_run_agent(log, outgoing))
            .unwrap_or_else(|| active.policy.agent.agent.clone());
        let from_native = native.is_some();
        let (policy, parent, prompt_run) = match native {
            Some((native_run, mut policy)) => {
                // As `session.compact` sends a past run's: the tools a run of
                // the session would send now.
                policy.historical_delegation = false;
                policy.goal_tools_enabled = matches!(
                    projection.meta.origin,
                    cookie_agent_protocol::SessionOrigin::Root
                );
                let binding = active_compaction_binding(&policy, log, native_run)?.clone();
                (policy, Some(binding), native_run)
            }
            None => ((*active.policy).clone(), None, run),
        };
        let mut internal_policy = self.internal_agent_policy(
            InternalAgentKind::ContextCompaction,
            &policy,
            parent.as_ref(),
        )?;
        // A handoff has `utility_model` after the compaction agent's own
        // models (section 6.4).
        for binding in self.utility_bindings(&policy) {
            if !internal_policy.models.contains(&binding) {
                if let Ok(persisted) = crate::policy::persisted_binding(&binding) {
                    internal_policy.agent.fallback_chain.push(persisted);
                }
                internal_policy.models.push(binding);
                internal_policy.cache_strategies.push(None);
            }
        }
        let Some(binding) = parent.or_else(|| internal_policy.models.first().cloned()) else {
            return Err(EngineError::Acp(format!(
                "can't hand the session to `{agent}`: no model is available to summarize it \
                 (the session used no native model, and `utility_model` is not set)"
            )));
        };
        let tools = if from_native {
            self.tool_definitions(session, &policy)?
        } else {
            Vec::new()
        };
        self.maybe_compact_context(CompactionInput {
            session,
            run,
            cancellation: &active.cancellation,
            binding: &binding,
            owner_policy: &policy,
            internal_policy: &internal_policy,
            tools: &tools,
            events: held,
            force: true,
            overflow_recovery: false,
            compacts_in_stream: false,
            in_stream_window: None,
            focus: None,
            origin: event_origin("engine:handoff"),
            reason: Some(Open::Known(CheckpointReason::AgentSwitch {
                from,
                to: agent.clone(),
                summarized_by: HandoffSummarizer::Native,
                fallback,
            })),
            handoff: Some(HandoffCompaction { prompt_run }),
        })
        .await
        .map(|_| ())
        .or_else(|error| match error {
            // The compaction's failure is told with the run's below.
            EngineError::CompactionCancelled(_) => Ok(()),
            error => Err(error),
        })
    }

    /// The available models of `utility_model`, as `policy`'s runtime binds
    /// them.
    fn utility_bindings(
        &self,
        policy: &crate::policy::FrozenRunPolicy,
    ) -> Vec<cookie_agent_protocol::FrozenModelBinding> {
        let config = self.inner.config.load();
        let variables = crate::runtime_snapshot::ModelVariables::of(&config.runtime);
        variables
            .selections(
                &policy.runtime.models,
                cookie_agent_config::ModelField::Utility,
                None,
                &mut Vec::new(),
            )
            .into_iter()
            .filter(|selection| {
                crate::runtime_snapshot::selection_available(&policy.runtime.models, selection)
            })
            .filter_map(|selection| {
                crate::model_snapshots::binding_for_selection(
                    &policy.runtime.current_manifest,
                    &policy.runtime.models,
                    &selection,
                )
                .ok()
            })
            .collect()
    }
}

/// Why the compaction of `run` committed no checkpoint after `before`: what
/// its last summary attempt recorded.
fn compaction_failure(events: &[Arc<StoredEvent>], run: RunId, before: u64) -> String {
    let outcome = events.iter().rev().find_map(|event| match &event.payload {
        Event::InternalAgentFinished {
            kind: InternalAgentKind::ContextCompaction,
            outcome,
            ..
        } if event.run_id == Some(run) && event.seq > before => Some(outcome),
        _ => None,
    });
    match outcome.and_then(Open::known) {
        Some(InternalAgentOutcome::Failed { failure }) => {
            format!("the summary failed: {}", failure.message.as_str())
        }
        Some(InternalAgentOutcome::Cancelled { .. } | InternalAgentOutcome::Interrupted { .. }) => {
            "the summary was stopped".to_owned()
        }
        Some(InternalAgentOutcome::Completed { .. }) => {
            "the summary came back empty or too long".to_owned()
        }
        None => "no summary was made".to_owned(),
    }
}

/// Where what a handoff summarizes ends: before the input the run `run`
/// takes, and before the run itself.
fn handoff_cut(state: &crate::events::LogState, run: RunId) -> u64 {
    [
        state.first_input_seq_since(state.input_boundary()),
        state.run_started(run).map(|event| event.seq),
    ]
    .into_iter()
    .flatten()
    .min()
    .map_or(u64::MAX, |first| first.saturating_sub(1))
}

/// The ACP agent that made the log's latest turn, when an ACP agent did.
pub(in crate::runtime) fn outgoing_acp_agent(log: &crate::events::EventLog) -> Option<AgentId> {
    let (_, model) = log.latest_turn_model()?;
    is_acp_model(&model)
        .then(|| AgentId::new(model.model_id().as_str()).ok())
        .flatten()
}

/// Whether `agent`'s conversation holds all that `events`, the session's model
/// context, holds since the checkpoint at `checkpoint` (0: none), section 6.1:
/// every turn since is its own, and its conversation started from that
/// checkpoint's summary, or with the session.
fn covers(events: &[Arc<StoredEvent>], agent: &AgentId, checkpoint: u64) -> bool {
    let own = cookie_agent_protocol::acp_model_selection(agent).model;
    let mut started = None;
    for (index, event) in events.iter().enumerate().rev() {
        match &event.payload {
            Event::ModelTurnCommitted { resolved_model, .. }
                if resolved_model.selection.model != own =>
            {
                return false;
            }
            Event::AcpSessionStarted { record }
                if &record.agent == agent && record.how == AcpSessionStart::New =>
            {
                started = Some((index, record.seeded_by_checkpoint));
                break;
            }
            // Its conversation started before the checkpoint.
            Event::ContextCheckpointCommitted { .. } => return false,
            _ => {}
        }
    }
    match started {
        Some((_, seeded)) if checkpoint > 0 => seeded == Some(checkpoint),
        // With the session: no turn came before it.
        Some((index, _)) => !events[..index]
            .iter()
            .any(|event| matches!(event.payload, Event::ModelTurnCommitted { .. })),
        None => false,
    }
}

impl Engine {
    /// The summary the ACP agent `from`, whose turns came last, writes of
    /// the session for `to`'s run `run`, asked in a fork of its conversation
    /// and recorded as the checkpoint (section 6.2). `Ok(Err(..))` when it
    /// gives none: why, or `None` when the run was cancelled meanwhile.
    async fn agent_summary(
        &self,
        active: &ActiveRun,
        run: RunId,
        to: &AgentId,
        from: &AgentId,
        events: &[Arc<StoredEvent>],
        incoming_acp: bool,
    ) -> Result<Result<Seed, NoAgentSummary>, EngineError> {
        let refuse = |why, detail: &str| Ok(Err(Some((why, detail.to_owned()))));
        let session = active.session;
        let log = self.inner.store.log(session)?;
        let state = log.state();
        let checkpoint = log.latest_checkpoint_seq();
        let own = cookie_agent_protocol::acp_model_selection(from).model;
        let resolved_model = events.iter().rev().find_map(|event| match &event.payload {
            Event::ModelTurnCommitted { resolved_model, .. }
                if resolved_model.selection.model == own =>
            {
                Some(resolved_model.clone())
            }
            _ => None,
        });
        let (Some(resolved_model), true) = (resolved_model, covers(events, from, checkpoint))
        else {
            return refuse(
                HandoffFallback::NoCoverage,
                "its conversation does not hold all of it",
            );
        };
        // Its conversation where its next turn would take it up.
        let (record, message_id) = match super::lifecycle::plan(&state, from) {
            super::lifecycle::Plan::Resume(record) => (record, None),
            super::lifecycle::Plan::Branch {
                from: record,
                message_id: Some(message_id),
                ..
            } => (record, Some(message_id)),
            _ => {
                return refuse(
                    HandoffFallback::NoCoverage,
                    "it has no conversation to fork",
                );
            }
        };
        let runtime = self.current_runtime();
        let Some(offers) = runtime
            .agents
            .get(from)
            .and_then(|resolved| resolved.acp.clone())
        else {
            return refuse(HandoffFallback::Unreachable, "no runtime offers it now");
        };
        let placed = match self.place_acp_agent(session, &offers) {
            Ok(placed) => placed,
            Err(error) => return refuse(HandoffFallback::Unreachable, &error.user_message()),
        };
        if placed.runtime != record.runtime_id || placed.agent != record.runtime_agent {
            return refuse(
                HandoffFallback::Unreachable,
                &format!(
                    "its conversation is on runtime `{}`, which does not run it now",
                    record.runtime_id
                ),
            );
        }
        let (process, _use) = match self
            .inner
            .acp
            .processes
            .acquire(&self.inner, &placed, Some(self.root_session_of(session)))
            .await
        {
            Ok(acquired) => acquired,
            Err(reason) => return refuse(HandoffFallback::Unreachable, &reason),
        };
        if !process.init().capabilities.session("fork") {
            return refuse(HandoffFallback::NoFork, "it does not offer `session/fork`");
        }
        if message_id.is_some() && process.fork_point.get().copied() != Some(true) {
            return refuse(
                HandoffFallback::NoFork,
                "it cannot fork at the point the session keeps",
            );
        }
        let forked = tokio::time::timeout(
            super::runner::SESSION_TIMEOUT,
            process.peer.request::<_, wire::SessionResponse>(
                wire::method::SESSION_FORK,
                &wire::ForkSessionRequest {
                    session_id: &record.acp_session_id,
                    cwd: &record.cwd,
                    additional_directories: &[],
                    mcp_servers: &[],
                    system_prompt: None,
                    meta: Some(match &message_id {
                        Some(message_id) => wire::air_fork_point(message_id),
                        None => wire::session_meta(),
                    }),
                },
            ),
        )
        .await;
        let (fork, response) = match forked {
            Ok(Ok(response)) => match response.session_id.clone().filter(|id| !id.is_empty()) {
                Some(fork) => (fork, response),
                None => {
                    return refuse(
                        HandoffFallback::NoFork,
                        "its fork came back without a session ID",
                    );
                }
            },
            Ok(Err(error)) => {
                return refuse(
                    HandoffFallback::NoFork,
                    &process
                        .exit_reason()
                        .unwrap_or_else(|| super::process::agent_error_message(&error)),
                );
            }
            Err(_) => return refuse(HandoffFallback::NoFork, "it did not answer `session/fork`"),
        };
        let mut receiver = process.route(&fork);
        // A planning mode, where the agent offers one, keeps it from acting;
        // its permission requests are denied either way.
        if let Some(mode) = super::runner::options_of(response.config_options.as_ref())
            .into_iter()
            .find(|option| {
                option.category.as_deref() == Some("mode")
                    && option.current_value != "plan"
                    && option.values.iter().any(|value| value.value == "plan")
            })
        {
            let _ = tokio::time::timeout(
                super::runner::SESSION_TIMEOUT,
                process.peer.request::<_, Value>(
                    wire::method::SESSION_SET_CONFIG_OPTION,
                    &wire::SetConfigOptionRequest {
                        session_id: &fork,
                        config_id: &mode.id,
                        value_type: "id",
                        value: Value::from("plan"),
                    },
                ),
            )
            .await;
        }
        let policy =
            self.internal_agent_policy(InternalAgentKind::ContextCompaction, &active.policy, None)?;
        let instruction = crate::runtime::compaction::compaction_instruction(
            &policy.agent.composed_prompt,
            None,
            checkpoint > 0,
        );
        let invocation_id = cookie_agent_protocol::InternalAgentInvocationId::new_v7();
        let internal_run_id = cookie_agent_protocol::InternalAgentRunId::new_v7();
        let kind = InternalAgentKind::ContextCompaction;
        let origin = || event_origin("engine:internal-agent");
        self.append(
            session,
            Some(run),
            origin(),
            Event::InternalAgentStarted {
                invocation_id,
                internal_run_id,
                kind,
                backend: InternalAgentBackend::Model { resolved_model },
                call: SafeInternalAgentCall {
                    name: safe_code("context_compaction"),
                    input_summary: safe_display(&format!(
                        "bounded context_compaction input ({} bytes), asked of `{from}`",
                        instruction.len()
                    )),
                    input_digest: Sha256Digest::of_bytes(instruction.as_bytes()),
                },
            },
        )
        .await?;
        let answer = self
            .ask_fork(
                &process,
                &fork,
                &mut receiver,
                &instruction,
                active,
                run,
                invocation_id,
            )
            .await;
        let deletes = process.init().capabilities.session("delete");
        super::lifecycle::end_agent_session(&process, &fork, !deletes, deletes).await;
        process.unroute(&fork);
        let limit = SummaryByteLimit::new(
            self.inner
                .config
                .load()
                .runtime
                .context_compaction
                .max_summary_bytes as u64,
        )
        .ok();
        let checked = match answer {
            Err(None) => {
                self.append(
                    session,
                    Some(run),
                    origin(),
                    Event::internal_agent_finished(
                        invocation_id,
                        internal_run_id,
                        kind,
                        InternalAgentOutcome::Cancelled {
                            reason: Some(safe_error("parent run cancelled")),
                        },
                    ),
                )
                .await?;
                return Ok(Err(None));
            }
            Err(Some(detail)) => Err(detail),
            Ok(text) => match limit.map(|limit| {
                InternalSummaryCheckpoint::new(
                    text.trim().to_owned(),
                    invocation_id,
                    internal_run_id,
                    limit,
                )
                .map(|checkpoint| (checkpoint, limit))
            }) {
                Some(Ok(parts)) => Ok(parts),
                _ => Err("its summary is longer than `max_summary_bytes`".to_owned()),
            },
        };
        let (summary, limit) = match checked {
            Ok(parts) => parts,
            Err(detail) => {
                self.append(
                    session,
                    Some(run),
                    origin(),
                    Event::internal_agent_finished(
                        invocation_id,
                        internal_run_id,
                        kind,
                        InternalAgentOutcome::Failed {
                            failure: InternalAgentFailure {
                                code: safe_code("agent_failure"),
                                message: safe_error(&detail),
                                retryable: false,
                                model_error: None,
                            },
                        },
                    ),
                )
                .await?;
                return refuse(HandoffFallback::NoAnswer, &detail);
            }
        };
        self.append(
            session,
            Some(run),
            origin(),
            Event::internal_agent_finished(
                invocation_id,
                internal_run_id,
                kind,
                InternalAgentOutcome::Completed {
                    result: SafeInternalAgentResult {
                        output_summary: safe_display(&format!(
                            "validated context_compaction output ({} bytes)",
                            summary.byte_length()
                        )),
                        output_digest: Sha256Digest::of_bytes(summary.summary().as_bytes()),
                    },
                },
            ),
        )
        .await?;
        // What it replaces: what follows the latest summary, through the cut.
        let cut = handoff_cut(&self.inner.store.log(session)?.state(), run);
        let base = events.iter().rev().find_map(|event| match &event.payload {
            Event::ContextCheckpointCommitted { commit }
                if matches!(commit.checkpoint, ContextCheckpoint::InternalSummary { .. }) =>
            {
                Some((event.seq, commit.boundaries.recent_from_seq))
            }
            _ => None,
        });
        let mut source_from_seq = base.map_or(1, |(seq, _)| seq.saturating_add(1));
        if let Some((_, Some(recent_from))) = base {
            source_from_seq = source_from_seq.min(recent_from);
        }
        // The agent's context as it last reported it.
        let usage = state.acp_context();
        let context_limit_tokens = usage
            .as_ref()
            .and_then(|usage| usage.size)
            .filter(|size| *size > 0)
            .unwrap_or(UNKNOWN_CONTEXT_TOKENS);
        let input_tokens_before = usage
            .as_ref()
            .map_or(context_limit_tokens, |usage| usage.used)
            .max(2);
        let input_tokens_after = summary
            .byte_length()
            .div_ceil(4)
            .min(input_tokens_before - 1);
        let commit = ContextCheckpointCommit {
            checkpoint: ContextCheckpoint::InternalSummary {
                checkpoint: summary,
                native: None,
                folded_tools: Default::default(),
            },
            boundaries: ContextCheckpointBoundaries {
                source_from_seq,
                source_through_seq: cut,
                input_through_seq: cut,
                prior_checkpoint_seq: (checkpoint > 0).then_some(checkpoint),
                recent_from_seq: None,
            },
            budgets: ContextCheckpointBudgets {
                context_limit_tokens,
                trigger_tokens: context_limit_tokens,
                input_tokens_before,
                input_tokens_after,
                keep_recent_tokens: 0,
                max_summary_bytes: limit,
            },
            reason: Some(Open::Known(CheckpointReason::AgentSwitch {
                from: from.clone(),
                to: to.clone(),
                summarized_by: HandoffSummarizer::Agent,
                fallback: None,
            })),
            // Incoming native runs already loaded their instructions and
            // memory. This handoff has not refreshed them, so keep them.
            context_fresh: incoming_acp,
        };
        if commit.validate().is_err() {
            return refuse(
                HandoffFallback::NoAnswer,
                "its summary does not make a checkpoint",
            );
        }
        self.append(
            session,
            Some(run),
            event_origin("engine:handoff"),
            Event::ContextCheckpointCommitted { commit },
        )
        .await?;
        self.cache_expiry_touch(session);
        let events = self.inner.store.log(session)?.model_context_events()?;
        Ok(
            latest_seed(&events, checkpoint.saturating_add(1)).ok_or(Some((
                HandoffFallback::NoAnswer,
                "its summary was not recorded".to_owned(),
            ))),
        )
    }

    /// Sends `instruction` to the agent's fork `fork` and takes its final
    /// message: the text of the last agent message of its turn, after any
    /// tool call. Its permission requests are denied and its questions
    /// declined. `Err(Some(why))` when it gives none, `Err(None)` when the
    /// run is cancelled.
    #[allow(clippy::too_many_arguments)]
    async fn ask_fork(
        &self,
        process: &super::process::AgentProcess,
        fork: &str,
        receiver: &mut tokio::sync::mpsc::UnboundedReceiver<SessionEvent>,
        instruction: &str,
        active: &ActiveRun,
        run: RunId,
        invocation_id: cookie_agent_protocol::InternalAgentInvocationId,
    ) -> Result<String, Option<String>> {
        let prompt = [wire::text_block(instruction)];
        let prompt_request = wire::PromptRequest {
            session_id: fork,
            prompt: &prompt,
        };
        let request = process
            .peer
            .request::<_, wire::PromptResponse>(wire::method::SESSION_PROMPT, &prompt_request);
        tokio::pin!(request);
        let deadline = tokio::time::sleep(AGENT_SUMMARY_TIMEOUT);
        tokio::pin!(deadline);
        let cancel = || async {
            let _ = process
                .peer
                .notify(
                    wire::method::SESSION_CANCEL,
                    &wire::SessionRef { session_id: fork },
                )
                .await;
        };
        let mut answered = false;
        let mut awaiting = std::collections::HashSet::new();
        let mut echoed = std::collections::HashSet::new();
        let mut streamed = std::collections::HashSet::new();
        // The `idle` that ended the work: its stop reason and error.
        let mut idle: Option<(Option<String>, Option<String>)> = None;
        let mut message: Option<String> = None;
        let mut text = String::new();
        loop {
            if answered && awaiting.is_empty() && idle.is_some() {
                break;
            }
            tokio::select! {
                biased;
                () = active.cancellation.cancelled() => {
                    cancel().await;
                    return Err(None);
                }
                () = &mut deadline => {
                    cancel().await;
                    return Err(Some(format!(
                        "it did not answer within {} minutes",
                        AGENT_SUMMARY_TIMEOUT.as_secs() / 60
                    )));
                }
                () = process.exited.cancelled() => {
                    return Err(Some(process
                        .exit_reason()
                        .unwrap_or_else(|| "the agent's process ended".to_owned())));
                }
                answer = &mut request, if !answered => match answer {
                    Ok(response) => {
                        answered = true;
                        if !echoed.contains(&response.message_id) {
                            awaiting.insert(response.message_id);
                        }
                    }
                    Err(error) => {
                        return Err(Some(process
                            .exit_reason()
                            .unwrap_or_else(|| super::process::agent_error_message(&error))));
                    }
                },
                event = receiver.recv() => match event {
                    None => return Err(Some("the agent's process ended".to_owned())),
                    Some(SessionEvent::Update(update)) => {
                        let id = update
                            .get("messageId")
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        match update.get("sessionUpdate").and_then(Value::as_str) {
                            Some("agent_message_chunk") => {
                                let chunk = update
                                    .get("content")
                                    .map(wire::content_text)
                                    .unwrap_or_default();
                                if id.is_some() && id != message {
                                    text.clear();
                                    message.clone_from(&id);
                                }
                                if let Some(id) = id {
                                    streamed.insert(id);
                                }
                                if !chunk.is_empty() {
                                    self.publish_transient(
                                        active.session,
                                        run,
                                        Event::InternalAgentTextDelta {
                                            invocation_id,
                                            text: chunk.clone(),
                                        },
                                    );
                                }
                                text.push_str(&chunk);
                            }
                            Some("agent_message")
                                if !id.as_ref().is_some_and(|id| streamed.contains(id)) =>
                            {
                                text = update
                                    .get("content")
                                    .and_then(Value::as_array)
                                    .map(|blocks| {
                                        blocks.iter().map(wire::content_text).collect::<String>()
                                    })
                                    .unwrap_or_default();
                                message = id;
                            }
                            // What it says before a tool call is not its answer.
                            Some("tool_call") => {
                                text.clear();
                                message = None;
                            }
                            Some("user_message" | "user_message_chunk") => {
                                if let Some(id) = id {
                                    awaiting.remove(&id);
                                    echoed.insert(id);
                                }
                                idle = None;
                            }
                            Some("state_update") => match update.get("state").and_then(Value::as_str) {
                                Some("idle") => {
                                    idle = Some((
                                        update
                                            .get("stopReason")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned),
                                        update
                                            .get("error")
                                            .map(|error| {
                                                error
                                                    .get("message")
                                                    .and_then(Value::as_str)
                                                    .map_or_else(|| error.to_string(), str::to_owned)
                                            }),
                                    ));
                                }
                                Some("running" | "requires_action") => idle = None,
                                _ => {}
                            },
                            _ => {}
                        }
                    }
                    Some(SessionEvent::Permission(request, incoming)) => {
                        let reject = request
                            .options
                            .iter()
                            .find(|option| option.kind.starts_with("reject"))
                            .map(|option| option.option_id.clone());
                        let _ = incoming
                            .respond(&wire::permission_outcome(reject.as_deref()))
                            .await;
                    }
                    Some(SessionEvent::BridgeCall { reply, .. }) => {
                        let _ = reply.send(super::runner::bridge_refusal());
                    }
                    Some(SessionEvent::Elicitation(_, incoming)) => {
                        super::elicitation::cancel(incoming);
                    }
                },
            }
        }
        match idle.and_then(|(stop, error)| match stop.as_deref() {
            None | Some("end_turn") => None,
            Some("error") => Some(error.unwrap_or_else(|| "its turn failed".to_owned())),
            Some(other) => Some(format!("its turn ended as `{other}`")),
        }) {
            Some(why) => Err(Some(why)),
            None if text.trim().is_empty() => Err(Some("it answered with no text".to_owned())),
            None => Ok(text),
        }
    }
}
