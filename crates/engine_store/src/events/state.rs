//! What a log's readers need of all its events, kept up to date as it grows
//! (`docs/site/specs/forever-sessions.md`, sections 3.1, 3.2, and 3.4):
//! opening a log folds it once, an append folds one event, and a revert folds
//! what stays again. A reader takes [`EventLog::state`](super::EventLog::state)
//! rather than passing over the list.
//!
//! Each fold has its reference in the `reference` module, the scan it
//! replaced, and tests compare the two at every event.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::Arc,
};

use cookie_agent_protocol::{
    AcpCommand, AcpContextUsage, AcpDetachReason, AcpDetached, AcpOptionChoice, AcpSessionRecord,
    AcpSessionStart, AgentId, ApprovalFinalOutcome, ApprovalId, ApprovalRecord, ApprovalRequest,
    ApprovalStatus, ApprovalStep, ApprovalUserDecision, AttachmentName, AttemptId, CacheTtlStamp,
    ClientResponseId, DelegatedContextTurn, DelegationStage, EventOrigin, EventPayload,
    InternalAgentInvocationId, InternalAgentKind, InternalAgentRunId, InvocationId, Open,
    OperationFingerprint, PersistedToolResult, ProducerMessageId, ProducerOwner, QueuedInputs,
    ResolvedModelRef, ReviewerOmitted, RevisionFold, RunId, RunOutcome, SafeErrorMessage,
    SafeToolError, SessionId, SessionModelState, SessionTitle, SessionTitleChange, Sha256Digest,
    StoredEvent, ToolCallId, ToolCallTermination, ToolTerminationOutcome, TreeApprovalGrant,
    UserContent,
};
use jiff::Timestamp;

use crate::goal_projection::{GoalProducerFold, GoalProducerProjection};

#[cfg(any(test, feature = "test-support"))]
pub mod reference;

/// How many of a log's first submitted inputs [`LogState::opening_inputs`] holds.
pub const OPENING_INPUTS: usize = 16;

const RESPONSES_REPLAY_OMITTED_REASONING_WARNING: &str =
    "Responses normalized fallback omitted reasoning without encrypted replay state";

/// The folds of a log's events. Shared with the readers handed it; an append
/// copies it only when one still holds it.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct LogState {
    acp: AcpState,
    model: SessionModelState,
    queue: QueuedInputs,
    producers: GoalProducerFold,
    inputs: InputFold,
    run: RunFold,
    #[serde(with = "crate::events::sorted::map")]
    calls: HashMap<ToolCallId, Arc<StoredEvent>>,
    approvals: ApprovalFold,
    once: OnceFacts,
    overlay_epoch: u64,
    #[serde(with = "crate::events::sorted::map")]
    internal_agents: HashMap<(InternalAgentInvocationId, InternalAgentRunId), OpenInternalAgent>,
    doom: DoomFold,
    loops: LoopFold,
    streak: RunStreak,
    latest_turn: Option<(RunId, u64)>,
    fallback: Option<(RunId, usize)>,
    request: RequestFold,
    opening_inputs: Vec<Arc<StoredEvent>>,
    messages: MessageIndex,
    latest_run_input: Option<Arc<StoredEvent>>,
    harvest: HarvestFold,
    /// The history format a `history_format_raised` raised the log to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    raised_format: Option<u32>,
}

impl LogState {
    /// Folds the next event of the log.
    pub fn observe(&mut self, event: &Arc<StoredEvent>) {
        self.harvest.observe(event);
        self.messages.observe(event, &self.producers);
        self.acp.observe(&event.payload);
        self.model.apply(event.run_id, &event.payload);
        self.queue.apply(event);
        self.run.observe(event, &self.producers);
        self.producers.observe_letting_go(event);
        self.inputs.observe(event);
        self.approvals.observe(event);
        self.once.observe(event);
        self.doom.observe(event);
        self.loops.observe(event);
        self.streak.observe(event);
        self.request.observe(event);
        if event.payload.session_permission_overlay().is_some() {
            self.overlay_epoch = event.seq;
        }
        match &event.payload {
            EventPayload::HistoryFormatRaised { history_format } => {
                self.raised_format = self.raised_format.max(Some(*history_format));
            }
            EventPayload::ToolCallStarted { start } => {
                self.calls.insert(start.tool_call_id, Arc::clone(event));
            }
            EventPayload::ToolCallTerminated { termination } => {
                self.calls.remove(&termination.tool_call_id);
            }
            EventPayload::RunStarted { .. } => self.latest_run_input = None,
            EventPayload::UserInputSubmitted { .. } => {
                if self.opening_inputs.len() < OPENING_INPUTS {
                    self.opening_inputs.push(Arc::clone(event));
                }
                if self.latest_run_input.is_none() && event.run_id == self.run_started_id() {
                    self.latest_run_input = Some(Arc::clone(event));
                }
            }
            EventPayload::InternalAgentStarted {
                invocation_id,
                internal_run_id,
                kind,
                ..
            } => {
                self.internal_agents.insert(
                    (*invocation_id, *internal_run_id),
                    OpenInternalAgent {
                        kind: *kind,
                        run: event.run_id,
                    },
                );
            }
            EventPayload::InternalAgentFinished {
                invocation_id,
                internal_run_id,
                ..
            } => {
                self.internal_agents
                    .remove(&(*invocation_id, *internal_run_id));
            }
            EventPayload::ModelTurnCommitted {
                input_through_seq, ..
            } => {
                if let Some(run) = event.run_id {
                    self.latest_turn = Some((run, *input_through_seq));
                }
            }
            EventPayload::ModelAttemptStarted { fallback_index, .. } => {
                if let Some(run) = event.run_id {
                    self.fallback = Some((run, *fallback_index as usize));
                }
            }
            EventPayload::ModelFallback {
                to_fallback_index, ..
            } => {
                if let Some(run) = event.run_id {
                    self.fallback = Some((run, *to_fallback_index as usize));
                }
            }
            _ => {}
        }
    }

    /// What the log says of the ACP agent `agent`: its latest ACP session,
    /// and what left that one behind.
    #[must_use]
    pub fn acp_agent(&self, agent: &AgentId) -> Option<&AcpAgentState> {
        self.acp
            .agents
            .iter()
            .find(|known| &known.record.agent == agent)
    }

    /// The option values the session last had with agent `agent` over
    /// declaration `runtime_agent`: the latest `acp_session_updated.options`
    /// before the ACP session that just started (the log's latest
    /// `acp_session_started`), as long as no earlier ACP session of another
    /// agent or declaration comes between. Empty when there are none.
    #[must_use]
    pub fn recorded_option_values(
        &self,
        agent: &AgentId,
        runtime_agent: &AgentId,
    ) -> &[(String, String)] {
        match &self.acp.options.latest {
            Some((latest, declaration)) if latest == agent && declaration == runtime_agent => {
                &self.acp.options.before_latest
            }
            _ => &[],
        }
    }

    /// The starting values the session was created with, the latest
    /// `acp_session_updated.starting_options`.
    #[must_use]
    pub fn acp_starting_options(&self) -> &[AcpOptionChoice] {
        self.acp.starting_options.as_deref().unwrap_or_default()
    }

    /// The commands the agent offered last.
    #[must_use]
    pub fn acp_commands(&self) -> Option<&[AcpCommand]> {
        self.acp.commands.as_deref()
    }

    /// The context use the log stored last.
    #[must_use]
    pub fn acp_context(&self) -> Option<AcpContextUsage> {
        self.acp.context
    }

    /// The context `agent`'s latest ACP session was given, frozen for the life
    /// of that session (`docs/site/specs/forever-sessions.md` section 3.4);
    /// empty when it was given none.
    #[must_use]
    pub fn acp_prompt_context(&self, agent: &AgentId) -> &[String] {
        self.acp_agent(agent)
            .and_then(|known| known.prompt_context.as_deref())
            .map_or(&[], Vec::as_slice)
    }

    /// The ACP sessions the log records that are the cookie session's own, each
    /// once, as first recorded: every one but those a fork left behind, which
    /// stay their source's.
    pub fn acp_own_records(&self) -> impl Iterator<Item = &AcpSessionRecord> {
        self.acp
            .records
            .iter()
            .filter(|record| !self.acp.inherited.contains(&record.acp_session_id))
    }

    /// Whether the log records an ACP session at all.
    #[must_use]
    pub fn has_acp_sessions(&self) -> bool {
        !self.acp.records.is_empty()
    }

    /// The session's accepted model selection, as committed turns advanced it.
    #[must_use]
    pub fn model(&self) -> &SessionModelState {
        &self.model
    }

    /// The session's queued inputs.
    #[must_use]
    pub fn queue(&self) -> &QueuedInputs {
        &self.queue
    }

    /// The session's goal and producer messages.
    #[must_use]
    pub fn producers(&self) -> Arc<GoalProducerProjection> {
        self.producers.projection()
    }

    /// Whether a producer message waits that no run admitted yet.
    #[must_use]
    pub fn producer_message_unadmitted(&self) -> bool {
        self.producers.has_unadmitted()
    }

    /// `input_through_seq` of the latest committed turn: what no later prompt
    /// carries again. [`Self::inputs_since`] reads from here on.
    #[must_use]
    pub fn input_boundary(&self) -> u64 {
        self.inputs.boundary
    }

    /// Where the input the session took after `boundary` starts in the log:
    /// the earliest submission of its user input or admission of its
    /// producer messages ([`Self::inputs_since`]); `None` when it took none.
    #[must_use]
    pub fn first_input_seq_since(&self, boundary: u64) -> Option<u64> {
        self.inputs
            .taken
            .iter()
            .filter(|taken| taken.seq() > boundary)
            .map(|taken| match taken {
                Taken::User { submission, .. } => submission.seq,
                Taken::Producer { seq, .. } => *seq,
            })
            .min()
    }

    /// The input the session took after `boundary`, which is at or after
    /// [`Self::input_boundary`], in log order: user input applied, and
    /// producer messages admitted.
    #[must_use]
    pub fn inputs_since(&self, boundary: u64) -> Vec<TakenInput<'_>> {
        debug_assert!(boundary >= self.inputs.boundary);
        self.inputs
            .taken
            .iter()
            .filter(|taken| taken.seq() > boundary)
            .filter_map(|taken| match taken {
                Taken::User { submission, .. } => match &submission.payload {
                    EventPayload::UserInputSubmitted { content, .. } => Some(TakenInput::User {
                        user_input_seq: submission.seq,
                        content,
                    }),
                    _ => None,
                },
                Taken::Producer { seq, message_id } => {
                    let message = self.producers.message(message_id)?;
                    (!message.discarded && message.admission.is_some_and(|(_, at)| at == *seq))
                        .then_some(TakenInput::Producer {
                            message_id: *message_id,
                            body: &message.body,
                            wake: matches!(message.producer_owner, ProducerOwner::AcpAgent { .. }),
                        })
                }
            })
            .collect()
    }

    /// Whether the input after `boundary` holds a wake of the agent's own (an
    /// admitted `acp_agent` producer message).
    #[must_use]
    pub fn woke_since(&self, boundary: u64) -> bool {
        self.inputs_since(boundary)
            .iter()
            .any(|input| matches!(input, TakenInput::Producer { wake: true, .. }))
    }

    /// The `user_input_submitted` records of `run` no `user_input_applied`
    /// answered yet, in log order, while the run is unfinished.
    pub fn unapplied_submissions(&self, run: RunId) -> impl Iterator<Item = u64> + '_ {
        self.inputs
            .submitted
            .values()
            .filter(move |event| event.run_id == Some(run))
            .map(|event| event.seq)
    }

    /// The `user_input_submitted` records of the latest run no
    /// `user_input_applied` answered yet, while the run is unfinished.
    pub fn all_unapplied_submissions(&self) -> impl Iterator<Item = u64> + '_ {
        self.inputs.submitted.keys().copied()
    }

    /// What a tree load takes from the log.
    #[must_use]
    pub fn harvest(&self) -> &HarvestFold {
        &self.harvest
    }

    /// The log's first `user_input_submitted` records, up to [`OPENING_INPUTS`]
    /// of them: what a session's title is generated from.
    #[must_use]
    pub fn opening_inputs(&self) -> &[Arc<StoredEvent>] {
        &self.opening_inputs
    }

    /// Where the log's newest messages are, for an approval reviewer.
    #[must_use]
    pub fn messages(&self) -> &MessageIndex {
        &self.messages
    }

    /// The first `user_input_submitted` of `run` when it is the log's latest
    /// run, which may have none yet; `None` when it is not.
    #[must_use]
    pub fn first_input_of_run(&self, run: RunId) -> Option<Option<&Arc<StoredEvent>>> {
        self.run_started(run)?;
        Some(self.latest_run_input.as_ref())
    }

    fn run_started_id(&self) -> Option<RunId> {
        self.run.started.as_ref().and_then(|started| started.run_id)
    }

    /// The `run_started` of the log's latest run.
    #[must_use]
    pub fn latest_run_started(&self) -> Option<&Arc<StoredEvent>> {
        self.run.started.as_ref()
    }

    /// The `run_started` of `run`, when it is the log's latest.
    #[must_use]
    pub fn run_started(&self, run: RunId) -> Option<&Arc<StoredEvent>> {
        self.run
            .started
            .as_ref()
            .filter(|event| event.run_id == Some(run))
    }

    /// The latest `system_prompt_composed` of `run`, when it is the log's
    /// latest run and a checkpoint inside it composed its system prompt
    /// afresh: the prompt its requests carry instead of its `run_started`
    /// one (`docs/site/specs/forever-sessions.md` section 5.2).
    #[must_use]
    pub fn run_prompt(&self, run: RunId) -> Option<&Arc<StoredEvent>> {
        self.run_started(run)?;
        self.run.prompt.as_ref()
    }

    /// The record of the prompt in force: the latest `system_prompt_composed`,
    /// or a `run_started` or `session_created` of history format 8 that
    /// carries its agent if that is later (`docs/site/specs/session-setup.md`
    /// section 5.2). `None` before any.
    #[must_use]
    pub fn prompt_in_force(&self) -> Option<&Arc<StoredEvent>> {
        self.run.in_force.as_ref()
    }

    /// The selection of the run whose prompt is in force; `None` for a
    /// creation snapshot's, and before any.
    #[must_use]
    pub fn prompt_in_force_selection(&self) -> Option<&cookie_agent_protocol::RunSelection> {
        self.run.in_force_selection.as_ref()
    }

    /// Whether the user's goal was unfinished as the latest run started.
    #[must_use]
    pub fn goal_open_at_run_start(&self) -> bool {
        self.run.goal_open_at_start
    }

    /// Whether runtimes came or went between the run before `run` and `run`,
    /// its latest; `None` when no run ended before it.
    #[must_use]
    pub fn machines_changed_before(&self, run: RunId) -> Option<bool> {
        self.run_started(run)?;
        self.run.machines_changed_before_start
    }

    /// The attachments the log attached since the latest run's end; `None`
    /// when no run ended.
    #[must_use]
    pub fn attached_since_run_end(&self) -> Option<&HashSet<AttachmentName>> {
        self.run.ended.then_some(&self.run.attached_since_end)
    }

    /// The `user_input_admitted` records of `run`, the log's latest, it has
    /// yet to submit.
    #[must_use]
    pub fn pending_inputs(&self, run: RunId) -> &[Arc<StoredEvent>] {
        if self.run_started(run).is_some() {
            &self.run.pending
        } else {
            &[]
        }
    }

    /// The `user_input_admitted` records the latest run never submitted,
    /// when a daemon restart ended it: the next run takes them, after the
    /// queued inputs that came before each
    /// (`docs/site/specs/restart-recovery.md` section 5).
    #[must_use]
    pub fn carried_inputs(&self) -> &[Arc<StoredEvent>] {
        &self.run.carried
    }

    /// The `user_input_admitted` records outside a run since the latest
    /// run's end that nothing recalled.
    #[must_use]
    pub fn runless_pending_inputs(&self) -> &[Arc<StoredEvent>] {
        &self.run.runless
    }

    /// Whether `run_finished` recorded `run` as cancelled or interrupted by
    /// a clean shutdown.
    #[must_use]
    pub fn run_stopped(&self, run: RunId) -> bool {
        self.run.stopped.contains(&run)
    }

    /// The model of `run`'s last attempt, when it is the latest run to try one.
    #[must_use]
    pub fn last_attempt_model(&self, run: RunId) -> Option<&ResolvedModelRef> {
        self.run
            .last_attempt
            .as_ref()
            .filter(|(attempted, _)| *attempted == run)
            .map(|(_, model)| model)
    }

    /// When the latest run ended, by the log's records.
    #[must_use]
    pub fn last_run_end(&self) -> Option<Timestamp> {
        self.run.last_end
    }

    /// The `tool_call_started` of the call `id`, while no termination
    /// recorded its end.
    #[must_use]
    pub fn open_call(&self, id: ToolCallId) -> Option<&Arc<StoredEvent>> {
        self.calls.get(&id)
    }

    /// The `tool_call_started` of every call no termination recorded the end
    /// of.
    pub fn open_calls(&self) -> impl Iterator<Item = &Arc<StoredEvent>> {
        self.calls.values()
    }

    /// The approval `id` while it is pending or escalated.
    #[must_use]
    pub fn open_approval(&self, id: ApprovalId) -> Option<&OpenApproval> {
        self.approvals.open.get(&id)
    }

    /// Every approval pending or escalated.
    pub fn open_approvals(&self) -> impl Iterator<Item = &OpenApproval> {
        self.approvals.open.values()
    }

    /// The approval that settled last, with the run that asked: a response
    /// reads back what it just settled.
    #[must_use]
    pub fn settled_approval(&self, id: ApprovalId) -> Option<&OpenApproval> {
        self.approvals
            .settled
            .as_ref()
            .filter(|settled| settled.record.request.approval_id() == id)
    }

    /// The first user decision recorded under `response`.
    #[must_use]
    pub fn response(&self, response: &ClientResponseId) -> Option<&Arc<UserDecision>> {
        self.approvals.responses.get(response)
    }

    /// The user's latest decision on the approval `id`.
    #[must_use]
    pub fn user_decision(&self, id: ApprovalId) -> Option<&Arc<UserDecision>> {
        self.approvals.decisions.get(&id)
    }

    /// How many times `run`, the log's latest, asked to approve `fingerprint`
    /// since the last reset: user input, or a different operation completing.
    #[must_use]
    pub fn doom_loop_repetitions(&self, run: RunId, fingerprint: &OperationFingerprint) -> u32 {
        if self.doom.run == Some(run) {
            self.doom.requests.get(fingerprint).copied().unwrap_or(0)
        } else {
            0
        }
    }

    /// The latest calls of `run` the loop guard compares, oldest first, when
    /// `run` is the log's latest run: those started since its latest input,
    /// with at least [`LOOP_WINDOW_CALLS`] up to each still open, and at most
    /// [`LOOP_HELD_CALLS`].
    #[must_use]
    pub fn loop_calls(&self, run: RunId) -> Option<&VecDeque<LoopCall>> {
        (self.loops.run == Some(run)).then_some(&self.loops.calls)
    }

    /// How the latest runs ended, as far back as anything cleared them.
    #[must_use]
    pub fn run_streak(&self) -> &RunStreak {
        &self.streak
    }

    /// The internal agents that started and did not finish.
    pub fn open_internal_agents(
        &self,
    ) -> impl Iterator<
        Item = (
            &(InternalAgentInvocationId, InternalAgentRunId),
            &OpenInternalAgent,
        ),
    > {
        self.internal_agents.iter()
    }

    /// The run of the latest committed turn and its `input_through_seq`.
    #[must_use]
    pub fn latest_turn(&self) -> Option<(RunId, u64)> {
        self.latest_turn
    }

    /// The latest run to try a model, and the fallback it is on.
    #[must_use]
    pub fn latest_fallback(&self) -> Option<(RunId, usize)> {
        self.fallback
    }

    /// The session's latest request; `None` when it has none with a cache TTL,
    /// or a checkpoint came after it.
    #[must_use]
    pub fn latest_request(&self) -> Option<&LatestRequest> {
        self.request.latest.as_ref()
    }

    /// The history format a `history_format_raised` raised the log to, if
    /// one did.
    #[must_use]
    pub fn raised_format(&self) -> Option<u32> {
        self.raised_format
    }

    /// The seq of the latest active rule update; 0 without one.
    #[must_use]
    pub fn permission_overlay_epoch(&self) -> u64 {
        self.overlay_epoch
    }

    /// What the log holds of a seed of `invocation`'s context.
    #[must_use]
    pub fn seed(&self, invocation: InvocationId, turns: &[DelegatedContextTurn]) -> Recorded {
        let Some(seeded) = self.once.seeds.get(&invocation) else {
            return Recorded::Absent;
        };
        let digest = seed_digest(turns);
        if seeded.iter().all(|known| *known == digest) {
            Recorded::Same
        } else {
            Recorded::Conflicting
        }
    }

    /// What the log holds of a delegated title `title` of `invocation`.
    #[must_use]
    pub fn delegated_title(
        &self,
        invocation: InvocationId,
        title: &SessionTitle,
    ) -> DelegatedTitle {
        let mut same = false;
        for (recorded, recorded_title) in &self.once.delegated_titles {
            if *recorded != invocation {
                return DelegatedTitle::OtherTitle;
            }
            if recorded_title != title {
                return DelegatedTitle::OtherOrigin;
            }
            same = true;
        }
        if self.once.other_title {
            DelegatedTitle::OtherTitle
        } else if same {
            DelegatedTitle::Same
        } else {
            DelegatedTitle::Absent
        }
    }

    /// Whether the log holds a `skill_loaded` of `name` with `body` since its
    /// latest checkpoint that composed the context afresh, which carries no
    /// skill.
    #[must_use]
    pub fn skill_loaded(&self, name: &str, body: &[u8]) -> bool {
        self.once
            .skills
            .contains(&(name.to_owned(), Sha256Digest::of_bytes(body)))
    }

    /// Keep the first notice that Responses omitted reasoning, not a copy
    /// on each later turn that replays the same history. Other warning
    /// strings are untouched. The flag comes from the first stored notice,
    /// so it survives checkpoints and restarts without a new log record.
    pub fn dedup_model_warnings(&self, warnings: &mut Vec<SafeErrorMessage>) {
        let mut seen = self.once.responses_replay_omitted_reasoning;
        warnings.retain(|warning| {
            warning.as_str() != RESPONSES_REPLAY_OMITTED_REASONING_WARNING
                || !std::mem::replace(&mut seen, true)
        });
    }

    /// Whether the log links the call to the child session.
    #[must_use]
    pub fn call_linked(&self, call: ToolCallId, child: SessionId) -> bool {
        self.once.links.contains(&(call, child))
    }

    /// Whether the log accepted the completion of the delegation `invocation`.
    #[must_use]
    pub fn delegation_completion_accepted(&self, invocation: InvocationId) -> bool {
        self.once.delegations_accepted.contains(&invocation)
    }
}

/// What the input of a turn came as ([`LogState::inputs_since`]).
#[derive(Clone, Debug, PartialEq)]
pub enum TakenInput<'a> {
    User {
        user_input_seq: u64,
        content: &'a UserContent,
    },
    Producer {
        message_id: ProducerMessageId,
        body: &'a UserContent,
        /// The agent made its wake's message: never sent to it.
        wake: bool,
    },
}

/// Whether a value the log may hold once is there ([`LogState::seed`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Recorded {
    Absent,
    Same,
    Conflicting,
}

/// What a delegated child's log holds of its title
/// ([`LogState::delegated_title`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DelegatedTitle {
    Absent,
    Same,
    /// The same delegation set another title.
    OtherOrigin,
    /// Something other than this delegation or the user set a title.
    OtherTitle,
}

/// One agent's ACP session as the log last recorded it.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct AcpAgentState {
    pub record: AcpSessionRecord,
    /// What left that session behind since it started, in log order.
    pub detached: Vec<AcpDetached>,
    /// What that session was given: the latest `prompt_context` recorded while
    /// it was the log's latest. It goes on the record after its session starts,
    /// so it is never another agent's. A resume or a fork carries it on, and a
    /// session that starts afresh has been told nothing.
    pub prompt_context: Option<Arc<Vec<String>>>,
}

/// Latest values of `acp_session_started` and `acp_session_updated`.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
struct AcpState {
    /// In the order the agents first appear.
    agents: Vec<AcpAgentState>,
    options: RecordedOptions,
    starting_options: Option<Vec<AcpOptionChoice>>,
    commands: Option<Vec<AcpCommand>>,
    context: Option<AcpContextUsage>,
    /// Every ACP session, each once, as first recorded.
    records: Vec<AcpSessionRecord>,
    /// The ACP sessions a fork left behind.
    #[serde(with = "crate::events::sorted::set")]
    inherited: HashSet<String>,
}

/// The chain of option values [`LogState::recorded_option_values`] reads.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
struct RecordedOptions {
    /// The agent and declaration of the log's latest ACP session.
    latest: Option<(AgentId, AgentId)>,
    /// The values in force as that session started.
    before_latest: Vec<(String, String)>,
    /// The latest values recorded after it, or before any session.
    since_latest: Option<Vec<(String, String)>>,
}

impl AcpState {
    fn observe(&mut self, payload: &EventPayload) {
        match payload {
            EventPayload::AcpSessionStarted { record } => {
                if !self
                    .records
                    .iter()
                    .any(|known| known.acp_session_id == record.acp_session_id)
                {
                    self.records.push(record.clone());
                }
                let key = (record.agent.clone(), record.runtime_agent.clone());
                self.options.before_latest = match self.options.since_latest.take() {
                    Some(options) => options,
                    None if self.options.latest.as_ref() == Some(&key) => {
                        std::mem::take(&mut self.options.before_latest)
                    }
                    None => Vec::new(),
                };
                self.options.latest = Some(key);
                match self
                    .agents
                    .iter_mut()
                    .find(|known| known.record.agent == record.agent)
                {
                    Some(known) => {
                        known.record = record.clone();
                        known.detached.clear();
                        if !continues_a_session(record.how) {
                            known.prompt_context = None;
                        }
                    }
                    None => self.agents.push(AcpAgentState {
                        record: record.clone(),
                        detached: Vec::new(),
                        prompt_context: None,
                    }),
                }
            }
            EventPayload::AcpSessionUpdated { update } => {
                if let Some(marker) = &update.detached {
                    if marker.reason != AcpDetachReason::Reverted {
                        self.inherited.insert(marker.acp_session_id.clone());
                    }
                    for known in &mut self.agents {
                        if marker.acp_session_id == known.record.acp_session_id {
                            known.detached.push(marker.clone());
                        }
                    }
                }
                if let Some(options) = &update.options {
                    self.options.since_latest = Some(
                        options
                            .iter()
                            .map(|option| (option.id.clone(), option.current_value.clone()))
                            .collect(),
                    );
                }
                if let Some(options) = &update.starting_options {
                    self.starting_options = Some(options.clone());
                }
                if let Some(commands) = &update.commands {
                    self.commands = Some(commands.clone());
                }
                if update.context.is_some() {
                    self.context = update.context;
                }
                if let Some(context) = &update.prompt_context
                    && let Some((latest, _)) = &self.options.latest
                    && let Some(known) = self
                        .agents
                        .iter_mut()
                        .find(|known| &known.record.agent == latest)
                {
                    known.prompt_context = Some(Arc::new(context.clone()));
                }
            }
            _ => {}
        }
    }
}

/// Whether an ACP session started this way goes on from an earlier one, and so
/// keeps what that one was given.
fn continues_a_session(how: AcpSessionStart) -> bool {
    matches!(
        how,
        AcpSessionStart::Resumed | AcpSessionStart::Loaded | AcpSessionStart::Forked
    )
}

/// The input after the latest committed turn's `input_through_seq`, which is
/// as far back as a prompt reads, with the body of each.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
struct InputFold {
    boundary: u64,
    /// `user_input_submitted` records no `user_input_applied` answered, until
    /// their run ends.
    submitted: BTreeMap<u64, Arc<StoredEvent>>,
    taken: Vec<Taken>,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
enum Taken {
    User {
        applied_seq: u64,
        submission: Arc<StoredEvent>,
    },
    Producer {
        seq: u64,
        message_id: ProducerMessageId,
    },
}

impl Taken {
    fn seq(&self) -> u64 {
        match self {
            Self::User { applied_seq, .. } => *applied_seq,
            Self::Producer { seq, .. } => *seq,
        }
    }
}

impl InputFold {
    fn observe(&mut self, event: &Arc<StoredEvent>) {
        match &event.payload {
            EventPayload::UserInputSubmitted { .. } => {
                self.submitted.insert(event.seq, Arc::clone(event));
            }
            EventPayload::UserInputApplied { user_input_seq } => {
                if let Some(submission) = self.submitted.remove(user_input_seq) {
                    self.taken.push(Taken::User {
                        applied_seq: event.seq,
                        submission,
                    });
                }
            }
            EventPayload::ProducerMessageAdmitted { message_id } => {
                self.taken.push(Taken::Producer {
                    seq: event.seq,
                    message_id: *message_id,
                });
            }
            EventPayload::ModelTurnCommitted {
                input_through_seq, ..
            } => {
                self.boundary = *input_through_seq;
                self.taken.retain(|taken| taken.seq() > *input_through_seq);
            }
            EventPayload::RunFinished { .. } => self.submitted.clear(),
            _ => {}
        }
    }
}

/// The latest run, and what stands around it.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
struct RunFold {
    started: Option<Arc<StoredEvent>>,
    /// The latest run's latest `system_prompt_composed`: the system prompt
    /// its requests carry, when a checkpoint inside it composed one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt: Option<Arc<StoredEvent>>,
    /// The prompt in force (`docs/site/specs/session-setup.md` section 5.2):
    /// the latest `system_prompt_composed`, or a `run_started` or
    /// `session_created` of history format 8 that carries its agent if that
    /// is later. Kept whole so a run reads it with no pass over the log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    in_force: Option<Arc<StoredEvent>>,
    /// The selection of the run whose prompt is in force, which a refresh
    /// point compares with: kept here, as that run may be long gone from the
    /// projection when later runs composed no prompt of their own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    in_force_selection: Option<cookie_agent_protocol::RunSelection>,
    goal_open_at_start: bool,
    /// A run ended.
    ended: bool,
    last_end: Option<Timestamp>,
    machines_changed_since_end: bool,
    machines_changed_before_start: Option<bool>,
    #[serde(with = "crate::events::sorted::set")]
    attached_since_end: HashSet<AttachmentName>,
    /// The latest run's admitted inputs not yet submitted.
    pending: Vec<Arc<StoredEvent>>,
    /// What `pending` held when a daemon restart ended the latest run: the
    /// next run takes it (`docs/site/specs/restart-recovery.md` section 5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    carried: Vec<Arc<StoredEvent>>,
    /// Whether the latest run's first input went in.
    initial_input_submitted: bool,
    runless: Vec<Arc<StoredEvent>>,
    /// The latest runs ended by cancellation or clean shutdown, oldest first.
    #[serde(rename = "cancelled")]
    stopped: VecDeque<RunId>,
    last_attempt: Option<(RunId, ResolvedModelRef)>,
}

/// How many stopped runs a log's state remembers.
const STOPPED_KEPT: usize = 16;

impl RunFold {
    fn observe(&mut self, event: &Arc<StoredEvent>, producers: &GoalProducerFold) {
        let current = self.started.as_ref().and_then(|started| started.run_id);
        let own = event.run_id.is_some() && event.run_id == current;
        match &event.payload {
            EventPayload::SessionCreated {
                creation_agent: Some(_),
                ..
            } => {
                self.in_force = Some(Arc::clone(event));
                self.in_force_selection = None;
            }
            EventPayload::RunStarted {
                agent, selection, ..
            } => {
                if agent.is_some() {
                    self.in_force = Some(Arc::clone(event));
                    self.in_force_selection = Some(selection.clone());
                }
                if event.run_id.is_some() {
                    self.started = Some(Arc::clone(event));
                    self.prompt = None;
                    self.goal_open_at_start = producers.goal_is_open();
                    self.machines_changed_before_start =
                        self.ended.then_some(self.machines_changed_since_end);
                    self.pending = self.runless.clone();
                    self.carried.clear();
                    self.initial_input_submitted = false;
                }
            }
            EventPayload::RunFinished { outcome } => {
                self.ended = true;
                self.machines_changed_since_end = false;
                self.attached_since_end.clear();
                self.runless.clear();
                if own {
                    if cookie_agent_protocol::restart_end(event.origin.as_ref(), outcome).is_some()
                    {
                        self.carried = std::mem::take(&mut self.pending);
                    } else {
                        self.pending.clear();
                    }
                }
                if event.run_id.is_some() {
                    self.last_end = self.last_end.max(Some(event.timestamp));
                }
                if let Some(run) = event.run_id
                    && !self.stopped.contains(&run)
                    && (matches!(outcome, Open::Known(RunOutcome::Cancelled { .. }))
                        || cookie_agent_protocol::restart_end(event.origin.as_ref(), outcome)
                            == Some(cookie_agent_protocol::RestartHow::Shutdown))
                {
                    self.stopped.push_back(run);
                    if self.stopped.len() > STOPPED_KEPT {
                        self.stopped.pop_front();
                    }
                }
            }
            EventPayload::RuntimeAttached { name, .. } => {
                self.machines_changed_since_end = true;
                self.attached_since_end.insert(name.clone());
            }
            EventPayload::RuntimeDetached { .. } => self.machines_changed_since_end = true,
            EventPayload::SystemPromptComposed { .. } => {
                self.in_force = Some(Arc::clone(event));
                self.in_force_selection = None;
                if own {
                    self.prompt = Some(Arc::clone(event));
                    if let Some(EventPayload::RunStarted { selection, .. }) =
                        self.started.as_ref().map(|started| &started.payload)
                    {
                        self.in_force_selection = Some(selection.clone());
                    }
                }
            }
            EventPayload::UserInputAdmitted { .. } => {
                if event.run_id.is_none() {
                    self.runless.push(Arc::clone(event));
                } else if own {
                    self.pending.push(Arc::clone(event));
                }
            }
            EventPayload::UserInputRecalled { user_input_seq, .. } => {
                if event.run_id.is_none() {
                    self.runless.retain(|input| input.seq != *user_input_seq);
                } else if own {
                    self.pending.retain(|input| input.seq != *user_input_seq);
                }
            }
            EventPayload::UserInputSubmitted { .. } if own => {
                if self.initial_input_submitted {
                    if !self.pending.is_empty() {
                        self.pending.remove(0);
                    }
                } else {
                    self.initial_input_submitted = true;
                }
            }
            EventPayload::ProducerMessageAdmitted { .. } if own => {
                self.initial_input_submitted = true;
            }
            EventPayload::ModelAttemptStarted { resolved_model, .. } => {
                if let Some(run) = event.run_id {
                    self.last_attempt = Some((run, resolved_model.clone()));
                }
            }
            _ => {}
        }
    }
}

/// An approval still pending or escalated, with the run that asked.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct OpenApproval {
    pub record: ApprovalRecord,
    pub run: Option<RunId>,
}

/// A user's decision on an approval, as an `approval_step` records it.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct UserDecision {
    pub approval_id: ApprovalId,
    pub decision: ApprovalUserDecision,
    pub feedback: Option<cookie_agent_protocol::ApprovalFeedback>,
    pub agent_option: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_rule: Option<cookie_agent_protocol::PermissionRuleKey>,
}

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
struct ApprovalFold {
    #[serde(with = "crate::events::sorted::map")]
    open: HashMap<ApprovalId, OpenApproval>,
    /// By `client_response_id`, the first of each.
    #[serde(with = "crate::events::sorted::map")]
    responses: HashMap<ClientResponseId, Arc<UserDecision>>,
    /// By approval, the latest of each.
    #[serde(with = "crate::events::sorted::map")]
    decisions: HashMap<ApprovalId, Arc<UserDecision>>,
    /// The approval that settled last.
    settled: Option<OpenApproval>,
    /// The latest decisions, oldest first: `responses` and `decisions` keep
    /// those of the newest [`DECISIONS_KEPT`], and of approvals still open.
    decided: VecDeque<(ApprovalId, ClientResponseId)>,
}

/// How many user decisions an approval fold keeps beyond those of open
/// approvals: a client's retry of a response, and an ACP agent's read of the
/// answer it just got, ask of the latest.
const DECISIONS_KEPT: usize = 16;

impl ApprovalFold {
    fn observe(&mut self, event: &Arc<StoredEvent>) {
        if let EventPayload::ApprovalRequested { request } = &event.payload {
            if self.settled.as_ref().is_some_and(|settled| {
                settled.record.request.approval_id() == request.approval_id()
            }) {
                self.settled = None;
            }
            self.open.insert(
                request.approval_id(),
                OpenApproval {
                    record: pending_record(event.session_id, request),
                    run: event.run_id,
                },
            );
            return;
        }
        if let EventPayload::ApprovalStep {
            approval_id,
            step:
                Open::Known(ApprovalStep::UserDecision {
                    client_response_id,
                    decision,
                    feedback,
                    agent_option,
                    session_rule,
                    ..
                }),
        } = &event.payload
        {
            let recorded = Arc::new(UserDecision {
                approval_id: *approval_id,
                decision: *decision,
                feedback: feedback.clone(),
                agent_option: agent_option.clone(),
                session_rule: session_rule.clone(),
            });
            self.responses
                .entry(client_response_id.clone())
                .or_insert_with(|| Arc::clone(&recorded));
            self.decisions.insert(*approval_id, recorded);
            self.decided
                .push_back((*approval_id, client_response_id.clone()));
            if self.decided.len() > DECISIONS_KEPT
                && let Some((approval, response)) = self.decided.pop_front()
            {
                if !self.decided.iter().any(|(_, kept)| *kept == response) {
                    self.responses.remove(&response);
                }
                if !self.open.contains_key(&approval)
                    && !self.decided.iter().any(|(kept, _)| *kept == approval)
                {
                    self.decisions.remove(&approval);
                }
            }
        }
        let Some(approval_id) = approval_event_id(&event.payload) else {
            return;
        };
        if let Some(open) = self.open.get_mut(&approval_id) {
            apply_approval_event(&mut open.record, &event.payload);
            if !matches!(
                open.record.status,
                ApprovalStatus::Pending | ApprovalStatus::Escalated
            ) {
                self.settled = self.open.remove(&approval_id);
                // Its decision goes with the rest, unless it is among the latest.
                if !self.decided.iter().any(|(kept, _)| *kept == approval_id) {
                    self.decisions.remove(&approval_id);
                }
            }
        } else if let Some(settled) = self
            .settled
            .as_mut()
            .filter(|settled| settled.record.request.approval_id() == approval_id)
        {
            apply_approval_event(&mut settled.record, &event.payload);
        }
    }
}

/// An approval as its request left it.
#[must_use]
pub fn pending_record(session_id: SessionId, request: &ApprovalRequest) -> ApprovalRecord {
    ApprovalRecord {
        session_id,
        request: request.clone(),
        status: ApprovalStatus::Pending,
        internal_decision: None,
        user_decision: None,
        final_decision: None,
    }
}

/// The approval a post-request lifecycle event belongs to.
#[must_use]
pub fn approval_event_id(payload: &EventPayload) -> Option<ApprovalId> {
    match payload {
        EventPayload::ApprovalStep { approval_id, .. }
        | EventPayload::ApprovalFinalized { approval_id, .. } => Some(*approval_id),
        _ => None,
    }
}

/// Folds a post-request lifecycle event into the approval it belongs to.
pub fn apply_approval_event(record: &mut ApprovalRecord, payload: &EventPayload) {
    match payload {
        EventPayload::ApprovalStep {
            step: Open::Known(step),
            ..
        } => match step {
            ApprovalStep::Evaluated { decision } => {
                record.internal_decision = Some(decision.clone());
            }
            ApprovalStep::Escalated { expires_at, .. } => {
                record.status = ApprovalStatus::Escalated;
                // The window an escalation opened is the record's.
                if expires_at.is_some() {
                    record.request = record.request.clone().with_expires_at(*expires_at);
                }
            }
            ApprovalStep::UserDecision { decision, .. } => {
                record.user_decision = Some(*decision);
            }
            ApprovalStep::DoomLoop { .. } => {}
        },
        // An outcome this build does not know is not an approval.
        EventPayload::ApprovalFinalized { outcome, .. } => match outcome.known() {
            Some(outcome) => {
                let decision = outcome.decision();
                record.status = match decision.outcome {
                    ApprovalFinalOutcome::Approved => ApprovalStatus::Approved,
                    ApprovalFinalOutcome::Rejected => ApprovalStatus::Rejected,
                    ApprovalFinalOutcome::Cancelled => ApprovalStatus::Cancelled,
                    ApprovalFinalOutcome::Expired => ApprovalStatus::Expired,
                };
                record.final_decision = Some(decision);
            }
            None => record.status = ApprovalStatus::Cancelled,
        },
        _ => {}
    }
}

/// An internal agent that started and did not finish.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct OpenInternalAgent {
    pub kind: InternalAgentKind,
    pub run: Option<RunId>,
}

/// What the doom-loop guard counts, for the latest run. It applies to every
/// approval of a session: an ACP agent's go through it too.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
struct DoomFold {
    run: Option<RunId>,
    /// The approvals asked for since the last reset, by operation.
    #[serde(with = "crate::events::sorted::map")]
    requests: HashMap<OperationFingerprint, u32>,
    /// The operation of each call started since the latest input and not ended.
    #[serde(with = "crate::events::sorted::map")]
    starts: HashMap<ToolCallId, OperationFingerprint>,
}

impl DoomFold {
    fn observe(&mut self, event: &StoredEvent) {
        if let EventPayload::RunStarted { .. } = &event.payload {
            if event.run_id.is_some() {
                *self = Self {
                    run: event.run_id,
                    ..Self::default()
                };
            }
            return;
        }
        if event.run_id.is_none() || event.run_id != self.run {
            return;
        }
        match &event.payload {
            EventPayload::UserInputSubmitted { .. } | EventPayload::UserInputApplied { .. } => {
                self.requests.clear();
                self.starts.clear();
            }
            EventPayload::ApprovalRequested { request } => {
                let count = self
                    .requests
                    .entry(request.operation_fingerprint().clone())
                    .or_default();
                *count = count.saturating_add(1);
            }
            EventPayload::ToolCallStarted { start } => {
                self.starts
                    .insert(start.tool_call_id, start.operation_fingerprint.clone());
            }
            EventPayload::ToolCallTerminated { termination } => {
                if let Some(operation) = self.starts.remove(&termination.tool_call_id)
                    && termination.outcome == ToolTerminationOutcome::Completed
                {
                    // A different operation completing resets the others.
                    self.requests.retain(|requested, _| *requested == operation);
                }
            }
            _ => {}
        }
    }
}

/// How many calls the loop guard compares, up to and including the one it
/// checks.
pub const LOOP_WINDOW_CALLS: usize = 64;

/// How many calls the loop guard's fold (`LoopFold`) holds at most: a call open while more than this
/// many others start is checked against what is left.
pub const LOOP_HELD_CALLS: usize = 4 * LOOP_WINDOW_CALLS;

/// One call of the latest run as the loop guard compares it.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct LoopCall {
    pub id: ToolCallId,
    pub fingerprint: OperationFingerprint,
    /// What the model saw of it, once it ended.
    pub observed: Option<LoopObserved>,
}

/// What the model saw of a call that ended.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub enum LoopObserved {
    /// Its output, without a loop warning, as a digest.
    Output(Sha256Digest),
    Error(SafeToolError),
    Missing,
}

impl LoopObserved {
    /// What `termination` showed the model.
    #[must_use]
    pub fn of(termination: &ToolCallTermination) -> Self {
        match (
            &termination.outcome,
            &termination.result,
            &termination.error,
        ) {
            (ToolTerminationOutcome::Completed, Some(result), _) => {
                Self::Output(Self::output_digest(&result.output))
            }
            (_, _, Some(error)) => Self::Error(error.clone()),
            _ => Self::Missing,
        }
    }

    /// The digest of `output` as the guard compares it: without the warning
    /// it may have appended.
    #[must_use]
    pub fn output_digest(output: &str) -> Sha256Digest {
        Sha256Digest::of_bytes(
            cookie_agent_protocol::model_text::without_loop_warning(output).as_bytes(),
        )
    }
}

/// The calls the loop guard compares, of the latest run since its latest
/// input (`docs/site/specs/forever-sessions.md` section 5.1): a native
/// model's context no longer reaches back to the run's start.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
struct LoopFold {
    run: Option<RunId>,
    calls: VecDeque<LoopCall>,
}

impl LoopFold {
    fn observe(&mut self, event: &StoredEvent) {
        if let EventPayload::RunStarted { .. } = &event.payload {
            if event.run_id.is_some() {
                *self = Self {
                    run: event.run_id,
                    calls: VecDeque::new(),
                };
            }
            return;
        }
        if event.run_id.is_none() || event.run_id != self.run {
            return;
        }
        match &event.payload {
            EventPayload::UserInputSubmitted { .. } | EventPayload::UserInputApplied { .. } => {
                self.calls.clear();
            }
            EventPayload::ToolCallStarted { start } => {
                self.calls.push_back(LoopCall {
                    id: start.tool_call_id,
                    fingerprint: start.operation_fingerprint.clone(),
                    observed: None,
                });
                self.let_go();
            }
            EventPayload::ToolCallTerminated { termination } => {
                if let Some(call) = self
                    .calls
                    .iter_mut()
                    .rev()
                    .find(|call| call.id == termination.tool_call_id)
                {
                    call.observed = Some(LoopObserved::of(termination));
                }
                self.let_go();
            }
            _ => {}
        }
    }

    /// Lets go of the calls no check can reach: those more than a window
    /// before the oldest open one, or before the latest when none is open.
    fn let_go(&mut self) {
        let held = loop_calls_held(&self.calls);
        self.calls.drain(..self.calls.len() - held);
    }
}

/// How many of `calls`, the newest, the loop guard can still compare.
pub(crate) fn loop_calls_held(calls: &VecDeque<LoopCall>) -> usize {
    let open = calls
        .iter()
        .position(|call| call.observed.is_none())
        .unwrap_or(calls.len());
    (calls.len() - open.saturating_sub(LOOP_WINDOW_CALLS - 1)).min(LOOP_HELD_CALLS)
}

/// How the latest runs ended, as far back as input, a resume, or a run's
/// success cleared them: what decides whether a producer's message may wake the
/// session.
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct RunStreak {
    /// The session's automatic runs were held, and nothing cleared that.
    pub held: bool,
    /// The hold is a daemon restart's, or the resume cleared one: a restart
    /// hold and its resume keep the failures before them
    /// (`docs/site/specs/restart-recovery.md` section 3).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restart_held: bool,
    /// The user stopped the latest run that did not fail.
    pub stopped: bool,
    /// The runs that failed since.
    pub failures: u32,
    /// The latest of their errors.
    pub last_error: Option<SafeErrorMessage>,
}

impl RunStreak {
    fn observe(&mut self, event: &StoredEvent) {
        match &event.payload {
            // A restart's hold keeps the count: the resumed run's failure
            // counts toward the retries as it would have.
            EventPayload::AutomaticRunsHeld {
                reason: Open::Known(cookie_agent_protocol::HeldReason::Restarted { .. }),
            } => {
                self.held = true;
                self.restart_held = true;
                self.stopped = false;
            }
            EventPayload::AutomaticRunsHeld { .. } => {
                *self = Self {
                    held: true,
                    ..Self::default()
                };
            }
            EventPayload::AutomaticRunsResumed {} if self.restart_held => {
                self.held = false;
                self.restart_held = false;
            }
            EventPayload::AutomaticRunsResumed {} | EventPayload::UserInputSubmitted { .. } => {
                *self = Self::default();
            }
            // A run a restart ended neither counts nor clears, as an
            // interrupted one does not.
            EventPayload::RunFinished { outcome }
                if cookie_agent_protocol::restart_end(event.origin.as_ref(), outcome).is_some() => {
            }
            EventPayload::RunFinished { outcome } => match outcome {
                Open::Known(RunOutcome::Cancelled { .. })
                    if event.origin.as_ref().is_some_and(stopped_by_user) =>
                {
                    *self = Self {
                        stopped: true,
                        ..Self::default()
                    };
                }
                Open::Known(RunOutcome::Failed { error, .. }) => {
                    self.stopped = false;
                    self.failures += 1;
                    self.last_error = Some(error.clone());
                }
                // A run a restart interrupted resumes; it neither counts nor
                // clears.
                Open::Known(RunOutcome::Interrupted { .. }) => {}
                _ => *self = Self::default(),
            },
            _ => {}
        }
    }
}

/// Whether `origin` is the user's: a stop by the user holds a session.
fn stopped_by_user(origin: &EventOrigin) -> bool {
    origin.as_str() == "user" || origin.as_str().starts_with("client:")
}

/// What the rule of a compaction before cache expiry reads of a session's latest
/// request. An ACP agent's usage carries a cache TTL too, so this serves ACP
/// sessions.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct LatestRequest {
    /// The sequence of its usage event.
    pub usage_seq: u64,
    /// When it was sent: its prepared request, else its usage event.
    pub sent_at: Timestamp,
    pub stamp: CacheTtlStamp,
    /// Its reported input plus output tokens.
    pub tokens: u64,
    pub model: ResolvedModelRef,
}

/// [`LatestRequest`], with the few recent attempts and turns that finding when it
/// was sent reads.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
struct RequestFold {
    latest: Option<LatestRequest>,
    /// When each recent attempt's request went out.
    attempts: VecDeque<(AttemptId, Timestamp)>,
    /// When each recently committed turn's request went out, by `model_turn_seq`.
    turns: VecDeque<(u64, Option<Timestamp>)>,
    /// An ACP agent compacted its conversation and no turn with content
    /// followed: the usage its run records then is the compaction's, which
    /// leaves nothing worth compacting again before the cache expires.
    #[serde(default)]
    agent_compacted: bool,
}

impl RequestFold {
    /// How many attempts and turns it remembers: a usage event follows its
    /// turn's commit closely, and a commit its attempt.
    const REMEMBERS: usize = 16;

    fn observe(&mut self, event: &StoredEvent) {
        match &event.payload {
            EventPayload::ContextCheckpointCommitted { .. } => self.latest = None,
            // Such as Claude Code's own compaction as its cache nears expiry.
            EventPayload::AcpSessionUpdated { update }
                if update.compaction.as_ref().is_some_and(|compaction| {
                    compaction.state == cookie_agent_protocol::AcpCompactionState::Completed
                }) =>
            {
                self.latest = None;
                self.agent_compacted = true;
            }
            EventPayload::ModelRequestPrepared { attempt_id, .. }
            | EventPayload::ModelAttemptStarted { attempt_id, .. } => {
                remember(&mut self.attempts, (*attempt_id, event.timestamp));
            }
            EventPayload::ModelTurnCommitted {
                model_turn_seq,
                attempt_id,
                turn,
                ..
            } => {
                if !turn.content.is_empty() {
                    self.agent_compacted = false;
                }
                let sent = self
                    .attempts
                    .iter()
                    .rev()
                    .find(|(attempt, _)| attempt == attempt_id)
                    .map(|(_, sent)| *sent);
                remember(&mut self.turns, (*model_turn_seq, sent));
            }
            EventPayload::ModelUsageRecorded {
                model_turn_seq,
                resolved_model,
                usage,
                cache_ttl,
                ..
            } => {
                if self.agent_compacted {
                    self.latest = None;
                    return;
                }
                self.latest = cache_ttl.map(|stamp| LatestRequest {
                    usage_seq: event.seq,
                    sent_at: self
                        .turns
                        .iter()
                        .rev()
                        .find(|(turn, _)| turn == model_turn_seq)
                        .and_then(|(_, sent)| *sent)
                        .unwrap_or(event.timestamp),
                    stamp,
                    tokens: usage
                        .input_tokens
                        .unwrap_or(0)
                        .saturating_add(usage.output_tokens.unwrap_or(0)),
                    model: resolved_model.clone(),
                });
            }
            _ => {}
        }
    }
}

fn remember<T>(list: &mut VecDeque<T>, item: T) {
    if list.len() == RequestFold::REMEMBERS {
        list.pop_front();
    }
    list.push_back(item);
}

/// Facts a log records once: a set of keys, which grows with the log but
/// stays small (section 3.1).
/// A delegation record a tree load hands over, with the revisions it was frozen
/// against.
#[derive(Clone, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct HarvestedDelegation {
    pub seq: u64,
    pub run: Option<RunId>,
    pub payload: EventPayload,
}

/// What a tree load takes from a log, whoever holds it in the tree: its grants,
/// its delegation records, and what the registry needs of it as a delegation's
/// parent (`docs/site/specs/forever-sessions.md` section 4.1). So neither a load
/// nor a registry rebuild reads the log for them.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct HarvestFold {
    /// Every grant, restart-stable or not.
    grants: Vec<TreeApprovalGrant>,
    /// Whether one of them is tainted is asked of the log when it is handed over,
    /// as damage found later can excuse or condemn an earlier record.
    delegations: Vec<HarvestedDelegation>,
    revisions: RevisionFold,
    /// The child each invocation started.
    #[serde(with = "crate::events::sorted::map")]
    started: HashMap<InvocationId, SessionId>,
    /// `(parent run, child)` of each queued delegation.
    queued: Vec<(RunId, SessionId)>,
    /// Delegations whose delivery a producer message accepted.
    producer_accepted: Vec<InvocationId>,
    /// Delegate calls that ended in the foreground with their child's result.
    #[serde(with = "crate::events::sorted::set")]
    reported: HashSet<ToolCallId>,
}

impl HarvestFold {
    fn observe(&mut self, event: &StoredEvent) {
        self.revisions.observe(&event.payload);
        match &event.payload {
            EventPayload::TreeApprovalGrantCommitted { grant } => self.grants.push(grant.clone()),
            EventPayload::DelegationProgressed {
                invocation_id,
                stage: Open::Known(DelegationStage::Started { child_session_id }),
            } => {
                self.started.insert(*invocation_id, *child_session_id);
            }
            EventPayload::DelegationProgressed {
                invocation_id,
                stage: Open::Known(DelegationStage::Queued { .. }),
            } => {
                if let (Some(run), Some(child)) = (event.run_id, self.started.get(invocation_id)) {
                    self.queued.push((run, *child));
                }
            }
            EventPayload::ProducerMessageAccepted {
                producer_owner: ProducerOwner::Delegation { invocation_id },
                ..
            } => self.producer_accepted.push(*invocation_id),
            EventPayload::ToolCallTerminated { termination } => {
                let call = termination.tool_call_id;
                if termination.result.as_ref().is_some_and(|result| {
                    result.background.is_none() && self.carries_child_result(call, result)
                }) {
                    self.reported.insert(call);
                } else {
                    self.reported.remove(&call);
                }
            }
            _ => {}
        }
        if crate::delegation_events::is_delegation_payload(&event.payload) {
            self.delegations.push(HarvestedDelegation {
                seq: event.seq,
                run: event.run_id,
                payload: crate::delegation_events::harvested(&event.payload, &self.revisions),
            });
        }
    }

    /// Whether `call` is a delegate call and `result` its child's.
    fn carries_child_result(&self, call: ToolCallId, result: &PersistedToolResult) -> bool {
        // Most calls name no session: no walk over the delegations for them.
        ["session_id", "child_session_id"]
            .iter()
            .any(|key| result.metadata.get(key).is_some())
            && self.delegations.iter().rev().any(|record| {
                matches!(&record.payload, EventPayload::DelegationReserved { reservation, .. }
                if reservation.parent_tool_call_id == call
                    && crate::delegation_events::delegate_result_matches_child(
                        result,
                        reservation.child_session_id,
                    ))
            })
    }

    /// Every grant of the log, in order.
    #[must_use]
    pub fn grants(&self) -> &[TreeApprovalGrant] {
        &self.grants
    }

    /// Every delegation record of the log, in order.
    #[must_use]
    pub fn delegations(&self) -> &[HarvestedDelegation] {
        &self.delegations
    }

    /// `(parent run, child)` of each queued delegation, in order.
    #[must_use]
    pub fn queued(&self) -> &[(RunId, SessionId)] {
        &self.queued
    }

    /// The delegations whose delivery a producer message accepted, in order.
    #[must_use]
    pub fn producer_accepted(&self) -> &[InvocationId] {
        &self.producer_accepted
    }

    /// The delegate calls that ended in the foreground with their child's
    /// result, which needs no other report.
    #[must_use]
    pub fn reported(&self) -> &HashSet<ToolCallId> {
        &self.reported
    }
}

/// How many of a log's newest messages [`MessageIndex`] places.
const INDEXED_MESSAGES: usize = 128;
/// How many of a log's first messages with the user's authority
/// [`MessageIndex`] places: the task, which a review always shows.
const INDEXED_TASKS: usize = 3;

/// Where a message an approval reviewer reads is in the log
/// (`docs/site/specs/approval-reviewer.md` section 4.2).
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct IndexedMessage {
    /// Its `user_input_submitted` or `producer_message_consumed`.
    pub seq: u64,
    /// A producer message's `producer_message_accepted`, which holds its text.
    pub accepted_seq: Option<u64>,
    pub at: Timestamp,
    /// Roughly how many tokens a review shows of it, never more than it does.
    pub tokens: u64,
    /// Which of the log's runs it came in, from one.
    pub run: u64,
    /// Whether it is that run's first.
    pub starts_run: bool,
}

/// Where the messages a subagent's approval reviewer opens with are in its
/// root's log, so that opening reads them and not the log
/// (`docs/site/specs/approval-reviewer.md` section 4.3). It holds positions,
/// never text, and only so many.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct MessageIndex {
    newest: VecDeque<IndexedMessage>,
    tasks: Vec<IndexedMessage>,
    /// How many messages the log holds, and their tokens.
    count: u64,
    tokens: u64,
    runs: u64,
    /// Whether a message came in the latest run.
    run_has_message: bool,
    /// The newest run that loaded an `AGENTS.md`, and where it did.
    agent_md: (Option<RunId>, Vec<u64>),
}

impl MessageIndex {
    fn observe(&mut self, event: &StoredEvent, producers: &GoalProducerFold) {
        let (accepted_seq, content, authority) = match &event.payload {
            EventPayload::RunStarted { .. } => {
                self.runs += 1;
                self.run_has_message = false;
                return;
            }
            EventPayload::AgentMdLoaded { .. } => {
                if self.agent_md.0 != event.run_id {
                    self.agent_md = (event.run_id, Vec::new());
                }
                self.agent_md.1.push(event.seq);
                return;
            }
            EventPayload::UserInputSubmitted { content, .. } => (
                None,
                content,
                event.origin.as_ref().is_some_and(|origin| {
                    let origin = origin.as_str();
                    origin == "user"
                        || origin.starts_with("client:")
                        || origin == "engine:delegation"
                }),
            ),
            EventPayload::ProducerMessageConsumed { message_id, .. } => {
                let Some(message) = producers
                    .message(message_id)
                    .filter(|message| !message.consumption_recorded)
                else {
                    return;
                };
                let Some(authority) = reviewed_message(&message.producer_owner) else {
                    return;
                };
                (Some(message.accepted_seq), &message.body, authority)
            }
            _ => return,
        };
        let message = IndexedMessage {
            seq: event.seq,
            accepted_seq,
            at: event.timestamp,
            // As the reviewer counts and caps a message's text.
            tokens: content.as_plain_text().len().div_ceil(4).min(2_000) as u64,
            run: self.runs,
            starts_run: !std::mem::replace(&mut self.run_has_message, true),
        };
        self.count += 1;
        self.tokens += message.tokens;
        if authority && self.tasks.len() < INDEXED_TASKS {
            self.tasks.push(message);
        }
        self.newest.push_back(message);
        if self.newest.len() > INDEXED_MESSAGES {
            self.newest.pop_front();
        }
    }

    /// The messages up to `until` that a review with `budget` tokens for them
    /// needs, in order, and what it leaves out: the log's first tasks, and the
    /// newest that fill half the budget, or all placed when all fit it.
    #[must_use]
    pub fn opening(
        &self,
        until: Timestamp,
        budget: u64,
    ) -> (Vec<IndexedMessage>, Option<ReviewerOmitted>) {
        let (mut count, mut tokens) = (self.count, self.tokens);
        let mut newest = self.newest.iter().rev().copied().peekable();
        while let Some(later) = newest.next_if(|message| message.at > until) {
            count -= 1;
            tokens -= later.tokens;
        }
        let enough = if tokens > budget { budget / 2 } else { budget };
        let mut read = 0;
        let mut messages = newest
            .take_while(|message| {
                let short = read <= enough;
                read += message.tokens;
                short
            })
            .collect::<Vec<_>>();
        let first = messages.last().map_or(u64::MAX, |message| message.seq);
        let tasks = self.tasks.iter().rev();
        messages.extend(tasks.filter(|task| task.seq < first && task.at <= until));
        messages.reverse();
        for message in &messages {
            count -= 1;
            tokens -= message.tokens;
        }
        let omitted = (count > 0).then_some(ReviewerOmitted {
            count,
            tokens,
            first_seq: 0,
        });
        (messages, omitted)
    }

    /// The `agent_md_loaded` records of the newest run that loaded any.
    #[must_use]
    pub fn agent_md(&self) -> &[u64] {
        &self.agent_md.1
    }
}

/// Whether an approval reviewer reads a producer message of `owner` as a
/// message, and if so whether it carries the user's authority, as a prompt the
/// user scheduled does. Results of the agent's own work and the engine's
/// reminders are none.
#[must_use]
pub fn reviewed_message(owner: &ProducerOwner) -> Option<bool> {
    match owner {
        ProducerOwner::External { source, .. } => Some(source.cron_job().is_some()),
        ProducerOwner::Agent { .. }
        | ProducerOwner::Subagent { .. }
        | ProducerOwner::AcpAgent { .. }
        | ProducerOwner::Unknown => Some(false),
        ProducerOwner::Delegation { .. }
        | ProducerOwner::Goal { .. }
        | ProducerOwner::GoalControl { .. }
        | ProducerOwner::Restart {}
        | ProducerOwner::Tool { .. } => None,
    }
}

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
struct OnceFacts {
    #[serde(with = "crate::events::sorted::map")]
    seeds: HashMap<InvocationId, Vec<Sha256Digest>>,
    /// The delegated titles up to the first title anything else set, which
    /// [`LogState::delegated_title`] reads no further than.
    delegated_titles: Vec<(InvocationId, SessionTitle)>,
    other_title: bool,
    #[serde(with = "crate::events::sorted::set")]
    skills: HashSet<(String, Sha256Digest)>,
    #[serde(with = "crate::events::sorted::set")]
    links: HashSet<(ToolCallId, SessionId)>,
    #[serde(with = "crate::events::sorted::set")]
    delegations_accepted: HashSet<InvocationId>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    responses_replay_omitted_reasoning: bool,
}

impl OnceFacts {
    fn observe(&mut self, event: &StoredEvent) {
        match &event.payload {
            EventPayload::ModelTurnCommitted { warnings, .. }
                if !self.responses_replay_omitted_reasoning =>
            {
                self.responses_replay_omitted_reasoning = warnings
                    .iter()
                    .any(|warning| warning.as_str() == RESPONSES_REPLAY_OMITTED_REASONING_WARNING);
            }
            EventPayload::DelegatedContextSeeded {
                invocation_id,
                turns,
            } => {
                self.seeds
                    .entry(*invocation_id)
                    .or_default()
                    .push(seed_digest(turns));
            }
            EventPayload::SessionTitleCommitted { change, .. } => match change {
                SessionTitleChange::DelegatedSet {
                    title,
                    invocation_id,
                } => {
                    if !self.other_title {
                        self.delegated_titles.push((*invocation_id, title.clone()));
                    }
                }
                SessionTitleChange::UserSet { .. }
                | SessionTitleChange::UserClear { .. }
                | SessionTitleChange::UserReset { .. } => {}
                _ => self.other_title = true,
            },
            EventPayload::SkillLoaded {
                name,
                rendered_body,
                ..
            } => {
                self.skills.insert((
                    name.clone(),
                    Sha256Digest::of_bytes(rendered_body.as_bytes()),
                ));
            }
            // A checkpoint that composed the context afresh carries no skill
            // (`docs/site/specs/forever-sessions.md` section 5.2): one loaded
            // before it shows the model its body when loaded again.
            EventPayload::ContextCheckpointCommitted { commit } if commit.context_fresh => {
                self.skills.clear();
            }
            EventPayload::ToolCallLinked {
                tool_call_id,
                child_session_id,
            } => {
                self.links.insert((*tool_call_id, *child_session_id));
            }
            EventPayload::ProducerMessageAccepted {
                producer_owner: ProducerOwner::Delegation { invocation_id },
                ..
            } => {
                self.delegations_accepted.insert(*invocation_id);
            }
            _ => {}
        }
    }
}

fn seed_digest(turns: &[DelegatedContextTurn]) -> Sha256Digest {
    Sha256Digest::of_bytes(&serde_json::to_vec(turns).expect("a seed's turns serialize"))
}

#[cfg(test)]
mod tests;
