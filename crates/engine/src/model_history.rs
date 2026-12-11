//! Role-safe Oven history assembly and durable turn conversion.

use std::{
    borrow::{Borrow, Cow},
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
};

use cookie_agent_protocol::model_text::{AgentMdSource, agent_md_turn};
use cookie_agent_protocol::{
    ACP_MODEL_PROVIDER, ArtifactRef, ArtifactReference, ContextCheckpoint, DelegatedContextRole,
    EventPayload, FrozenModelBinding, ModelFinishReason, ModelSelection, NativeContextScope,
    NativeReplayArtifact, Open, PersistedAssistantPart, PersistedContentValue, PersistedFilePart,
    PersistedFileSource, PersistedModelTurn, PersistedToolContent, PersistedToolResult,
    ReplayDecision, ReplayDisposition, ResolvedModelRef, SafeCode, SafeErrorMessage,
    ScopedAgentMdDelivery, SessionId, Sha256Digest, StoredEvent, ToolAttachment, ToolCallId,
    ToolEmittedContent, ToolEmittedMessage, ToolEmittedMessageRole, ToolTerminationOutcome, Usage,
    UserContent, UserContentPart,
};
use oven_sdk::{
    AdapterId, AssistantMessage, AssistantPart, CompletedTurn, ContentValue, CustomPart, FilePart,
    FileSource, Finish, FinishReason, HistoryTurn, InputPart, ModelError,
    NativeContextScope as OvenNativeContextScope, NativeContextWindow as OvenNativeContextWindow,
    NativeReplayArtifact as OvenReplayArtifact, ProviderId, ReasoningPart,
    ReplayDecision as OvenReplayDecision, ReplayDisposition as OvenReplayDisposition, ResourceId,
    SourcePart, SystemMessage, SystemPart, TextPart, ToolApprovalPart, ToolCallPart, ToolContent,
    ToolMessage, ToolResultPart, UserMessage,
};
use thiserror::Error;

use crate::{ArtifactRouter, SessionArtifacts, goal_projection::GoalProducerProjection};

mod acp;
mod responses_switch;
mod scoped_agent_md;
pub(crate) use scoped_agent_md::ScopedRequestVisibility;

/// Whether the outgoing ACP conversation recorded completing a compaction,
/// but does not have a usable marker for native replay.
pub(crate) fn acp_compaction_needs_summary<E: Borrow<StoredEvent>>(events: &[E]) -> bool {
    let replay = acp::replay(&crate::events::event_refs(events));
    replay.completed && replay.marker.is_none()
}

// The text the engine adds to the model's input lives in the protocol
// crate, so the clients show the user the same bytes.
pub(crate) use cookie_agent_protocol::model_text::{
    COMPACTION_SUMMARY_PREFIX, COMPACTION_SUMMARY_SUFFIX, INTERRUPTED_TURN_MARKER,
    TOOL_EMITTED_SYSTEM_USER_MARKER, framed_compaction_summary, tool_output_elision_marker,
};

/// The turns of `history` the coming checkpoint keeps before its summary:
/// the system prompt and the turns before the conversation. The coming
/// checkpoint composes the context afresh, so no loaded skill sits there
/// (`docs/site/specs/forever-sessions.md` section 5.2); `fresh` is what it
/// read, when it did, and otherwise the turns are the current ones.
pub(crate) fn checkpoint_retained_history<E: Borrow<StoredEvent>>(
    history: &[HistoryTurn],
    events: &[E],
    fresh: Option<&FreshTurns>,
    summary: Option<&str>,
) -> Vec<HistoryTurn> {
    let events = crate::events::event_refs(events);
    let events = events.as_slice();
    let pinned_count = pinned_history_len(events, Floors::fresh_at(u64::MAX), fresh);
    let mut history = history.iter();
    let mut retained = history.next().cloned().into_iter().collect::<Vec<_>>();
    retained.extend(
        history
            .filter(|turn| !is_framed_summary_turn(turn))
            .take(pinned_count)
            .cloned(),
    );
    if let Some(summary) = summary {
        retained.push(HistoryTurn::user(user_text(&framed_compaction_summary(
            summary,
        ))));
    }
    retained
}

fn is_framed_summary_turn(turn: &HistoryTurn) -> bool {
    matches!(
        turn,
        HistoryTurn::User(message)
            if matches!(message.content.as_slice(), [InputPart::Text(text)]
                if text.text.starts_with(COMPACTION_SUMMARY_PREFIX)
                    && text.text.ends_with(COMPACTION_SUMMARY_SUFFIX))
    )
}

fn retained_artifact_id(reference: &ArtifactReference) -> Result<&str, HistoryError> {
    let digest = reference
        .uri
        .strip_prefix("artifact://sha256/")
        .ok_or_else(|| HistoryError::Corrupt("invalid retained artifact reference".into()))?;
    Sha256Digest::new(digest)
        .map_err(|_| HistoryError::Corrupt("invalid retained artifact digest".into()))?;
    Ok(digest)
}

#[derive(Debug, Error)]
pub enum HistoryError {
    #[error("stored model history is corrupt: {0}")]
    Corrupt(String),
    #[error("model history artifact failure: {0}")]
    Artifact(#[from] std::io::Error),
    #[error("model history could not be represented: {0}")]
    Model(Box<ModelError>),
    /// The latest checkpoint is a provider window alone, written before
    /// windows were kept beside a summary, and this request cannot use it:
    /// the covered events must be summarized first.
    #[error(
        "the session's latest checkpoint is a provider window this model cannot use, and it has no summary"
    )]
    UnsummarizedNativeCheckpoint,
    /// A local request-assembly failure, not a provider failure to retry.
    #[error(
        "cannot safely replay Responses history after changing models (turn {turn_seq}): {reason}"
    )]
    UnsafeResponsesModelSwitch { turn_seq: u64, reason: &'static str },
}

impl From<ModelError> for HistoryError {
    fn from(error: ModelError) -> Self {
        Self::Model(Box::new(error))
    }
}

#[must_use]
pub(crate) fn wire_model(binding: &FrozenModelBinding) -> ResolvedModelRef {
    crate::policy::wire_resolved(binding)
}

pub(crate) fn persist_turn(
    mut turn: CompletedTurn,
    store: &ArtifactRouter,
    session: SessionId,
    binding: &FrozenModelBinding,
) -> Result<(PersistedModelTurn, Vec<SafeErrorMessage>), HistoryError> {
    turn.finish
        .provider_metadata
        .remove(responses_switch::SOURCE_WIRE_MODEL);
    if let Some(source) = turn
        .finish
        .native_replay
        .as_ref()
        .and_then(OvenReplayArtifact::source_wire_model_id)
    {
        turn.finish.provider_metadata.insert(
            responses_switch::SOURCE_WIRE_MODEL.into(),
            serde_json::Value::String(source.as_str().into()),
        );
    }
    let mut warnings = turn
        .warnings
        .iter()
        .map(|warning| {
            SafeErrorMessage::new(sanitize_control_free(warning, SafeErrorMessage::MAX_BYTES))
                .map_err(|error| HistoryError::Corrupt(error.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let usage = persist_usage(turn.finish.usage, &turn.message.content);
    let content = turn
        .message
        .content
        .into_iter()
        .map(|part| persist_assistant_part(part, store, session, &mut warnings))
        .collect::<Result<_, _>>()?;
    Ok((
        PersistedModelTurn {
            content,
            provider_options: turn.message.provider_options,
            finish_reason: persist_finish_reason(turn.finish.finish_reason),
            usage,
            response_metadata: turn.finish.response_metadata,
            provider_metadata: turn.finish.provider_metadata,
            native_replay: turn
                .finish
                .native_replay
                .map(|artifact| persist_replay(artifact, binding))
                .transpose()?,
        },
        coalesce_warnings(warnings),
    ))
}

fn adapter_replay_warning(
    decision: &OvenReplayDecision,
    binding: &FrozenModelBinding,
) -> Option<ReplayDecision> {
    let disposition = match &decision.disposition {
        OvenReplayDisposition::Replayed
        | OvenReplayDisposition::NoArtifact
        | OvenReplayDisposition::ReconstructedNormalized => return None,
        OvenReplayDisposition::DiscardedForeignAdapter { found, expected } => {
            ReplayDisposition::DiscardedForeignAdapter {
                found: exact_adapter_code(found.as_str()),
                expected: exact_adapter_code(expected.as_str()),
            }
        }
        OvenReplayDisposition::DiscardedForeignScope { found, expected } => {
            let found = scope_selection(found);
            let expected = scope_selection(expected);
            if found.model == expected.model {
                ReplayDisposition::DiscardedForeignVariant {
                    found: found.variant,
                    expected: binding.selection.variant.clone(),
                }
            } else {
                ReplayDisposition::DiscardedForeignModelSelection {
                    found,
                    expected: binding.selection.clone(),
                }
            }
        }
        OvenReplayDisposition::DiscardedInvalidPayload { reason } => {
            ReplayDisposition::DiscardedInvalidPayload {
                reason: safe_replay_reason(reason),
            }
        }
    };
    Some(ReplayDecision {
        history_index: decision.history_index as u64,
        disposition,
    })
}

/// Visit only warnings; a normal replay can contain thousands of successes.
pub(crate) fn replay_warnings<'a>(
    decisions: &'a [OvenReplayDecision],
    binding: &'a FrozenModelBinding,
    preflight: &'a [ReplayDecision],
) -> impl Iterator<Item = ReplayDecision> + 'a {
    preflight
        .iter()
        .filter(|decision| {
            matches!(
                decision.disposition,
                ReplayDisposition::DiscardedForeignAdapter { .. }
                    | ReplayDisposition::DiscardedForeignVariant { .. }
                    | ReplayDisposition::DiscardedForeignModelSelection { .. }
                    | ReplayDisposition::DiscardedInvalidPayload { .. }
            )
        })
        .cloned()
        .chain(
            decisions
                .iter()
                .filter_map(|decision| adapter_replay_warning(decision, binding)),
        )
}

/// History items borrow from the event log; only the final `HistoryTurn`s own
/// their content.
enum LogicalTurn<'a> {
    System(Cow<'a, str>),
    User(UserMessage),
    SeedAssistant(Cow<'a, str>),
    Assistant(Box<AssistantRecord<'a>>),
}

struct AssistantRecord<'a> {
    /// Owned only when dropping unanswered calls has to edit the turn.
    turn: std::borrow::Cow<'a, PersistedModelTurn>,
    run_id: Option<cookie_agent_protocol::RunId>,
    model_turn_seq: u64,
    resolved_model: &'a ResolvedModelRef,
    calls: Vec<CallRecord<'a>>,
    /// The turn an interrupt cut off. The marker that annotates it is injected
    /// only when the restored turn actually survives as assistant content, so a
    /// reasoning-only salvage, whose reasoning is never replayed, does not
    /// leave a dangling user-role marker.
    interrupted: bool,
    /// The turn is at or before a `native_replay_cut`: its reasoning is not
    /// replayed.
    reasoning_cut: bool,
    /// The checkpoint tail left out one of its calls.
    tail_dropped: bool,
    /// Where the turn was committed, and the prefix it was made in.
    prefix: AssistantPrefix,
}

/// An assistant turn of an assembled history: where it was committed and the
/// request prefix it was made in, when recorded (frozen context spec,
/// section 4). A turn not from the log (a delegated seed) has neither.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct AssistantPrefix {
    pub(crate) seq: u64,
    pub(crate) fingerprint: Option<cookie_agent_protocol::Sha256Digest>,
}

/// The raw events the latest checkpoint keeps from before it, rendered
/// against the first tool round after it (deferred tools in cookie,
/// section 8.3).
#[derive(Default)]
struct CheckpointTail<'a> {
    /// The latest checkpoint's sequence number.
    checkpoint_seq: Option<u64>,
    /// The eager tools of the first round after it.
    round: Option<HashSet<&'a str>>,
}

impl<'a> CheckpointTail<'a> {
    fn of(events: &[&'a StoredEvent]) -> Self {
        let Some(checkpoint) = events.iter().rposition(|event| {
            matches!(
                event.payload,
                EventPayload::ContextCheckpointCommitted { .. }
            )
        }) else {
            return Self::default();
        };
        let round = events[checkpoint..]
            .iter()
            .find_map(|event| match &event.payload {
                EventPayload::ToolRoundStarted { tools, .. } => {
                    Some(tools.iter().map(|tool| tool.name.as_str()).collect())
                }
                _ => None,
            });
        Self {
            checkpoint_seq: Some(events[checkpoint].seq),
            round,
        }
    }

    /// Whether the event at `seq` is from before the checkpoint.
    fn covers(&self, seq: u64) -> bool {
        self.checkpoint_seq
            .is_some_and(|checkpoint| seq < checkpoint)
    }

    /// Whether a call to `tool` at `seq` is left out: its tool left with the
    /// round, or it loaded tools the round now declares up front.
    fn drops_call(&self, seq: u64, tool: &str) -> bool {
        self.covers(seq)
            && self.round.as_ref().is_some_and(|round| {
                crate::deferred_tools::loads_tools(tool)
                    // A `tool_call` ran a tool of its own, whose result
                    // still says something after its round.
                    || (!round.contains(tool) && tool != crate::deferred_tools::TOOL_CALL)
            })
    }
}

struct CallRecord<'a> {
    model_call_id: &'a cookie_agent_protocol::ModelCallId,
    provider_item_id: Option<&'a cookie_agent_protocol::ProviderItemId>,
    content_index: usize,
    /// Unlike ordinary history restoration, Responses switch replay needs a
    /// result from this exact call occurrence, not a best-effort ID match.
    exact_owner: bool,
    result_seq: Option<u64>,
    engine_call_id: Option<ToolCallId>,
    result: Option<ToolResultPart>,
    additional_messages: &'a [ToolEmittedMessage],
    scoped_instructions: Vec<(u64, &'a ScopedAgentMdDelivery)>,
    in_stream_result: bool,
}

#[cfg_attr(test, derive(Debug, PartialEq))]
pub(crate) struct ModelContext {
    pub(crate) history: Vec<HistoryTurn>,
    pub(crate) native_context: Option<OvenNativeContextWindow>,
    pub(crate) replay_decisions: Vec<ReplayDecision>,
    /// One per assistant turn of `history`, in order.
    pub(crate) assistant_prefixes: Vec<AssistantPrefix>,
    /// The user file labels of `history`, which a request settles once its
    /// media are fitted ([`crate::media::settle_file_labels`]).
    pub(crate) file_labels: crate::media::FileLabels,
    pub(crate) scoped_instructions: scoped_agent_md::RenderedScopedRounds,
}

fn latest_checkpoint<'a>(
    events: &[&'a StoredEvent],
) -> Option<&'a cookie_agent_protocol::ContextCheckpointCommit> {
    events.iter().rev().find_map(|event| match &event.payload {
        EventPayload::ContextCheckpointCommitted { commit } => Some(commit),
        _ => None,
    })
}

/// The latest checkpoint that carries a summary, with its summary: the one
/// summary views build on. A provider window alone, which builds before
/// 1.29.0 wrote, is passed over, so its covered events read from the log.
pub(crate) fn latest_summary_checkpoint<'a>(
    events: &[&'a StoredEvent],
) -> Option<(
    &'a StoredEvent,
    &'a cookie_agent_protocol::ContextCheckpointCommit,
    &'a str,
)> {
    events.iter().rev().find_map(|event| match &event.payload {
        EventPayload::ContextCheckpointCommitted { commit } => match &commit.checkpoint {
            ContextCheckpoint::InternalSummary { checkpoint, .. } => {
                Some((*event, commit, checkpoint.summary()))
            }
            ContextCheckpoint::NativeWindow { .. } => None,
        },
        _ => None,
    })
}

/// How many previous summaries the next compaction sees. An ACP summary
/// replaces its seed, but not a Cookie summary it was not given.
pub(crate) fn compaction_summary_count<E: Borrow<StoredEvent>>(events: &[E]) -> usize {
    let events = crate::events::event_refs(events);
    let cookie = latest_summary_checkpoint(&events).map(|(event, _, _)| event.seq);
    let marker = acp::replay_marker(&events);
    usize::from(marker.is_some())
        + usize::from(cookie.is_some() && !marker.is_some_and(|marker| marker.seeded_by == cookie))
}

/// Whether a checkpoint through `through_seq` that pins its older context, as
/// one without `context_fresh` does, keeps `event`: every loaded skill, and
/// `latest_pinned_seqs`.
fn is_pinned_event(event: &StoredEvent, latest_pinned_seqs: &[u64], through_seq: u64) -> bool {
    event.seq <= through_seq
        && (matches!(event.payload, EventPayload::SkillLoaded { .. })
            || latest_pinned_seqs.contains(&event.seq))
}

/// The events pinned as the latest of their kind: the current `AGENTS.md`
/// context and the latest memory snapshot.
fn latest_pinned_seqs(events: &[&StoredEvent]) -> Vec<u64> {
    latest_agent_md_events(events)
        .iter()
        .chain(latest_memory_event(events).iter())
        .map(|event| event.seq)
        .collect()
}

/// What a checkpoint keeps of the context before the conversation from
/// before itself.
#[derive(Clone, Copy)]
enum Pins {
    /// Nothing: it composed the context afresh (`context_fresh`).
    None,
    /// Every loaded skill, and the latest `AGENTS.md` and memory records, as
    /// a checkpoint an earlier build wrote does.
    Older,
}

impl Pins {
    fn of(commit: &cookie_agent_protocol::ContextCheckpointCommit) -> Self {
        if commit.context_fresh {
            Self::None
        } else {
            Self::Older
        }
    }
}

#[derive(Clone, Copy)]
enum CheckpointSelectionMode {
    InternalSummary,
    NativeWindow,
}

fn selected_checkpoint_events<'a>(
    events: &[&'a StoredEvent],
    source_through_seq: u64,
    recent_from_seq: Option<u64>,
    close_dependencies: bool,
    mode: CheckpointSelectionMode,
    pins: Pins,
) -> Vec<&'a StoredEvent> {
    let latest_pinned_seqs = match pins {
        Pins::Older => latest_pinned_seqs(events),
        Pins::None => Vec::new(),
    };
    let pins_older = matches!(pins, Pins::Older);
    let pending_producer_admissions = match mode {
        CheckpointSelectionMode::InternalSummary => GoalProducerProjection::from_events(events)
            .messages
            .into_iter()
            .filter(|message| !message.consumed && !message.discarded)
            .filter_map(|message| message.admission.map(|(_, seq)| seq))
            .collect::<HashSet<_>>(),
        CheckpointSelectionMode::NativeWindow => HashSet::new(),
    };
    let mut selected = events
        .iter()
        .filter(|event| {
            (pins_older && is_pinned_event(event, &latest_pinned_seqs, source_through_seq))
                || pending_producer_admissions.contains(&event.seq)
                || recent_from_seq
                    .is_some_and(|from| (from..=source_through_seq).contains(&event.seq))
                || event.seq > source_through_seq
        })
        .cloned()
        .collect::<Vec<_>>();
    if close_dependencies {
        close_event_dependencies(events, &mut selected);
    }
    selected.sort_by_key(|event| event.seq);
    selected.dedup_by_key(|event| event.seq);
    selected
}

fn select_acp_replay<'a>(
    events: &[&'a StoredEvent],
    selected: &mut Vec<&'a StoredEvent>,
    marker: &acp::ReplayMarker<'_>,
) {
    let pending = GoalProducerProjection::from_events(events)
        .messages
        .into_iter()
        .filter(|message| !message.consumed && !message.discarded)
        .filter_map(|message| message.admission.map(|(_, seq)| seq))
        .collect::<HashSet<_>>();
    selected.retain(|event| !marker.replaces(event) || pending.contains(&event.seq));
    close_event_dependencies(events, selected);
    selected.sort_by_key(|event| event.seq);
    selected.dedup_by_key(|event| event.seq);
}

fn close_event_dependencies<'a>(events: &[&'a StoredEvent], selected: &mut Vec<&'a StoredEvent>) {
    // Applied inputs and late tool completions can refer to events before the retained range.
    loop {
        let selected_seqs = selected
            .iter()
            .map(|event| event.seq)
            .collect::<HashSet<_>>();
        let mut required_seqs = HashSet::new();
        for event in selected.iter() {
            match &event.payload {
                EventPayload::UserInputApplied { user_input_seq } => {
                    required_seqs.insert(*user_input_seq);
                }
                EventPayload::ToolCallStarted { start } => {
                    if let Some(commit) = events.iter().rev().find(|candidate| {
                        candidate.seq <= event.seq
                            && candidate.run_id == event.run_id
                            && matches!(&candidate.payload,
                                EventPayload::ModelTurnCommitted { model_turn_seq, turn, .. }
                                    if *model_turn_seq == start.owner.model_turn_seq
                                        && turn.content.iter().any(|part| matches!(part,
                                            PersistedAssistantPart::ToolCall { id, .. }
                                                if id == &start.owner.model_call_id)))
                    }) {
                        required_seqs.insert(commit.seq);
                    }
                }
                EventPayload::ToolCallTerminated { termination } => {
                    if let Some(start) = events.iter().rev().find(|candidate| {
                        candidate.seq <= event.seq
                            && candidate.run_id == event.run_id
                            && matches!(&candidate.payload,
                                EventPayload::ToolCallStarted { start }
                                    if start.tool_call_id == termination.tool_call_id)
                    }) {
                        required_seqs.insert(start.seq);
                    }
                }
                _ => {}
            }
        }
        let additions = events
            .iter()
            .filter(|event| {
                required_seqs.contains(&event.seq) && !selected_seqs.contains(&event.seq)
            })
            .cloned()
            .collect::<Vec<_>>();
        if additions.is_empty() {
            break;
        }
        selected.extend(additions);
    }
}

/// The `AGENTS.md` and memory turns a checkpoint read as it began, to sit
/// before the conversation once it commits with `context_fresh`
/// (`docs/site/specs/forever-sessions.md` section 5.2): what a projection of
/// it counts, before the log holds them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FreshTurns {
    pub(crate) agent_md: Option<String>,
    pub(crate) memory: Option<String>,
}

/// Checkpoints the log does not hold yet, such as one being projected.
#[derive(Clone, Copy, Debug, Default)]
struct Floors {
    /// A skill before it sits before the conversation, unless `fresh` says
    /// otherwise.
    pin: Option<u64>,
    /// It composes the context afresh: no skill before it sits before the
    /// conversation.
    fresh: Option<u64>,
}

impl Floors {
    fn pinning(seq: u64) -> Self {
        Self {
            pin: Some(seq),
            fresh: None,
        }
    }

    fn fresh_at(seq: u64) -> Self {
        Self {
            pin: Some(seq),
            fresh: Some(seq),
        }
    }
}

fn pinned_history_len(
    events: &[&StoredEvent],
    floors: Floors,
    fresh: Option<&FreshTurns>,
) -> usize {
    let boundary = context_boundary(events).max(floors.pin);
    let fresh_floor = latest_fresh_checkpoint(events).max(floors.fresh);
    let (agent_md, memory) = match fresh {
        Some(fresh) => (fresh.agent_md.is_some(), fresh.memory.is_some()),
        None => (
            !latest_agent_md_events(events).is_empty(),
            latest_memory_turn(events).is_some(),
        ),
    };
    usize::from(agent_md)
        + usize::from(memory)
        + events
            .iter()
            .filter(|event| pinned_skill(event, boundary, fresh_floor))
            .count()
}

/// The latest checkpoint that composed the context afresh.
fn latest_fresh_checkpoint(events: &[&StoredEvent]) -> Option<u64> {
    events.iter().rev().find_map(|event| match &event.payload {
        EventPayload::ContextCheckpointCommitted { commit } if commit.context_fresh => {
            Some(event.seq)
        }
        _ => None,
    })
}

/// Where the context before the conversation was last composed between
/// compactions or at one: the latest checkpoint or refresh (frozen context
/// spec, section 6).
fn context_boundary(events: &[&StoredEvent]) -> Option<u64> {
    events.iter().rev().find_map(|event| {
        matches!(
            event.payload,
            EventPayload::ContextCheckpointCommitted { .. } | EventPayload::ContextRefreshed { .. }
        )
        .then_some(event.seq)
    })
}

/// The latest refresh, before which in-place additions are folded into the
/// turns before the conversation.
fn latest_refresh(events: &[&StoredEvent]) -> Option<u64> {
    events.iter().rev().find_map(|event| {
        matches!(event.payload, EventPayload::ContextRefreshed { .. }).then_some(event.seq)
    })
}

/// Whether a skill sits with the turns before the conversation: one loaded
/// before the latest checkpoint or refresh. A later one renders where it was
/// loaded (frozen context spec, section 6.4). So does one loaded before a
/// checkpoint that composed the context afresh, the latest such being
/// `fresh_floor`: it is a turn like any other, kept where it was loaded or
/// summarized (`docs/site/specs/forever-sessions.md` section 5.2).
fn pinned_skill(event: &StoredEvent, boundary: Option<u64>, fresh_floor: Option<u64>) -> bool {
    matches!(event.payload, EventPayload::SkillLoaded { .. })
        && boundary.is_some_and(|boundary| event.seq < boundary)
        && fresh_floor.is_none_or(|fresh| event.seq > fresh)
}

fn insert_summary(
    assembled: &mut AssembledHistory,
    events: &[&StoredEvent],
    summary: &str,
    floors: Floors,
    fresh: Option<&FreshTurns>,
) {
    let history_index = 1 + pinned_history_len(events, floors, fresh);
    assembled.history.insert(
        history_index,
        HistoryTurn::user(user_text(&framed_compaction_summary(summary))),
    );
    for decision in &mut assembled.replay_decisions {
        if decision.history_index >= history_index as u64 {
            decision.history_index += 1;
        }
    }
}

/// The context a checkpoint through `source_through_seq` that is not
/// committed yet would give, keeping the events from `recent_from_seq` after
/// `summary`. It composes the context afresh, so `fresh` holds the turns it
/// read for before the conversation, and no skill loaded before it is pinned
/// (`docs/site/specs/forever-sessions.md` section 5.2).
#[allow(clippy::too_many_arguments)]
pub(crate) fn project_summary_context<E: Borrow<StoredEvent>>(
    events: &[E],
    store: &ArtifactRouter,
    binding: &FrozenModelBinding,
    composed_prompt: &str,
    source_through_seq: u64,
    recent_from_seq: Option<u64>,
    summary: &str,
    fresh: Option<&FreshTurns>,
) -> Result<ModelContext, HistoryError> {
    let events = crate::events::event_refs(events);
    summary_context(
        &events,
        store,
        binding,
        composed_prompt,
        (source_through_seq, recent_from_seq),
        summary,
        Pins::None,
        Floors::fresh_at(source_through_seq.saturating_add(1)),
        fresh,
        None,
        false,
    )
}

/// The context a summary checkpoint through `range.0` gives, keeping the
/// events from `range.1` after `summary`, with what it pins.
#[allow(clippy::too_many_arguments)]
fn summary_context(
    events: &[&StoredEvent],
    store: &ArtifactRouter,
    binding: &FrozenModelBinding,
    composed_prompt: &str,
    (source_through_seq, recent_from_seq): (u64, Option<u64>),
    summary: &str,
    pins: Pins,
    floors: Floors,
    fresh: Option<&FreshTurns>,
    checkpoint_seq: Option<u64>,
    project_responses_switch: bool,
) -> Result<ModelContext, HistoryError> {
    let mut selected = selected_checkpoint_events(
        events,
        source_through_seq,
        recent_from_seq,
        true,
        CheckpointSelectionMode::InternalSummary,
        pins,
    );
    let marker = checkpoint_seq.and_then(|_| acp::replay_marker(events));
    if let Some(marker) = &marker {
        select_acp_replay(events, &mut selected, marker);
    }
    let mut assembled = assemble_history_with_replay(
        &selected,
        events,
        store,
        binding,
        composed_prompt,
        floors,
        ReplayExtras::new(fresh, marker.as_ref())
            .project_responses_switch(project_responses_switch),
    )?;
    if !marker.is_some_and(|marker| marker.seeded_by == checkpoint_seq) {
        insert_summary(&mut assembled, events, summary, floors, fresh);
    }
    Ok(ModelContext {
        history: assembled.history,
        native_context: None,
        replay_decisions: assembled.replay_decisions,
        assistant_prefixes: assembled.assistant_prefixes,
        file_labels: assembled.file_labels,
        scoped_instructions: assembled.scoped_instructions,
    })
}

/// Leaves the reasoning out of `history`: every assistant turn's reasoning
/// parts and its native replay, keeping its text and tool calls. A request
/// built from it replays no reasoning block, so a provider that binds them to
/// the conversation they were made in (Anthropic's thinking-binding check)
/// has none to refuse (`docs/site/specs/thinking-replay-recovery.md`).
pub(crate) fn strip_reasoning(history: &mut [HistoryTurn]) {
    for turn in history {
        if let HistoryTurn::Assistant(turn) = turn {
            turn.message
                .content
                .retain(|part| !matches!(part, AssistantPart::Reasoning(_)));
            turn.finish.native_replay = None;
        }
    }
}

pub(crate) fn compaction_prefix_history<E: Borrow<StoredEvent>>(
    events: &[E],
    store: &ArtifactRouter,
    binding: &FrozenModelBinding,
    composed_prompt: &str,
    recent_from_seq: Option<u64>,
) -> Result<Vec<HistoryTurn>, HistoryError> {
    let events = crate::events::event_refs(events);
    let events = events.as_slice();
    let Some(recent_from_seq) = recent_from_seq else {
        return Ok(summary_view(events, store, binding, composed_prompt, false)?.history);
    };
    let marker = acp::replay_marker(events);
    let (mut visible, prior_summary) =
        if let Some((checkpoint, commit, summary)) = latest_summary_checkpoint(events) {
            (
                selected_checkpoint_events(
                    events,
                    commit.boundaries.source_through_seq,
                    commit.boundaries.recent_from_seq,
                    true,
                    CheckpointSelectionMode::InternalSummary,
                    Pins::of(commit),
                ),
                (!marker
                    .as_ref()
                    .is_some_and(|marker| marker.seeded_by == Some(checkpoint.seq)))
                .then_some(summary),
            )
        } else {
            (events.to_vec(), None)
        };
    if let Some(marker) = &marker {
        select_acp_replay(events, &mut visible, marker);
    }
    // The summarizer sees what it replaces, loaded skills included, which the
    // checkpoint does not carry (`docs/site/specs/forever-sessions.md`
    // section 5.2), and the current `AGENTS.md` and memory it is told to omit.
    let latest_pinned_seqs = latest_pinned_seqs(events);
    visible.retain(|event| event.seq < recent_from_seq || latest_pinned_seqs.contains(&event.seq));
    close_event_dependencies(events, &mut visible);
    visible.sort_by_key(|event| event.seq);
    visible.dedup_by_key(|event| event.seq);
    let mut assembled = assemble_history_with_replay(
        &visible,
        events,
        store,
        binding,
        composed_prompt,
        Floors::default(),
        ReplayExtras::new(None, marker.as_ref()),
    )?;
    if let Some(summary) = prior_summary {
        insert_summary(&mut assembled, events, summary, Floors::default(), None);
    }
    Ok(assembled.history)
}

pub(crate) fn compaction_tail_candidates<E: Borrow<StoredEvent>>(events: &[E]) -> Vec<u64> {
    let events = crate::events::event_refs(events);
    let events = events.as_slice();
    #[derive(Default)]
    struct Group {
        start: u64,
        end: u64,
        unresolved_calls: usize,
    }

    let marker = acp::replay_marker(events);
    let mut visible = if let Some((_, commit, _)) = latest_summary_checkpoint(events) {
        selected_checkpoint_events(
            events,
            commit.boundaries.source_through_seq,
            commit.boundaries.recent_from_seq,
            true,
            CheckpointSelectionMode::InternalSummary,
            Pins::of(commit),
        )
    } else {
        events.to_vec()
    };
    if let Some(marker) = &marker {
        select_acp_replay(events, &mut visible, marker);
    }
    // A kept tail starts in the window: a group that starts at a record
    // pinned before it, an input submitted or a message admitted there,
    // would reach back past what the log holds of that range
    // (`docs/site/specs/forever-sessions.md` section 12, phase 6).
    let window_start = crate::events::model_context::context_window_start(events).unwrap_or(0);
    let visible_seqs = visible
        .iter()
        .map(|event| event.seq)
        .collect::<HashSet<_>>();
    let producer_admissions = GoalProducerProjection::from_events(events)
        .messages
        .into_iter()
        .filter(|message| !message.discarded)
        .filter_map(|message| message.admission.map(|(_, seq)| seq))
        .collect::<HashSet<_>>();
    let submitted = events
        .iter()
        .filter_map(|event| match event.payload {
            EventPayload::UserInputSubmitted { .. } => Some(event.seq),
            _ => None,
        })
        .collect::<HashSet<_>>();
    let mut groups = Vec::<Group>::new();
    let mut pending = HashMap::<
        (
            cookie_agent_protocol::RunId,
            cookie_agent_protocol::ModelCallId,
        ),
        VecDeque<usize>,
    >::new();
    let mut started = HashMap::<(cookie_agent_protocol::RunId, ToolCallId), usize>::new();
    let mut terminated = HashSet::new();

    for event in &visible {
        match &event.payload {
            EventPayload::UserInputApplied { user_input_seq }
                if submitted.contains(user_input_seq) =>
            {
                groups.push(Group {
                    start: *user_input_seq,
                    end: event.seq,
                    ..Group::default()
                });
            }
            EventPayload::MessageInjected { role, .. }
                if *role != cookie_agent_protocol::ExtensionMessageRole::Tool =>
            {
                groups.push(Group {
                    start: event.seq,
                    end: event.seq,
                    ..Group::default()
                });
            }
            EventPayload::ProducerMessageAdmitted { .. }
                if producer_admissions.contains(&event.seq) =>
            {
                groups.push(Group {
                    start: event.seq,
                    end: event.seq,
                    ..Group::default()
                });
            }
            EventPayload::DelegatedContextSeeded { turns, .. } if !turns.is_empty() => {
                groups.push(Group {
                    start: event.seq,
                    end: event.seq,
                    ..Group::default()
                });
            }
            EventPayload::ModelTurnCommitted { turn, .. } => {
                let in_stream_results = turn
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        PersistedAssistantPart::ToolResult { tool_call_id, .. } => {
                            Some(tool_call_id.as_str())
                        }
                        _ => None,
                    })
                    .collect::<HashSet<_>>();
                let index = groups.len();
                let mut unresolved_calls = 0;
                if let Some(run_id) = event.run_id {
                    for id in turn.content.iter().filter_map(|part| match part {
                        PersistedAssistantPart::ToolCall { id, .. }
                            if !in_stream_results.contains(id.as_str()) =>
                        {
                            Some(id)
                        }
                        _ => None,
                    }) {
                        unresolved_calls += 1;
                        pending
                            .entry((run_id, id.clone()))
                            .or_default()
                            .push_back(index);
                    }
                }
                groups.push(Group {
                    start: event.seq,
                    end: event.seq,
                    unresolved_calls,
                });
            }
            EventPayload::ToolCallStarted { start } => {
                let Some(run_id) = event.run_id else { continue };
                if let Some(index) = pending
                    .get_mut(&(run_id, start.owner.model_call_id.clone()))
                    .and_then(VecDeque::pop_front)
                {
                    started.insert((run_id, start.tool_call_id), index);
                }
            }
            EventPayload::ToolCallTerminated { termination } => {
                let Some(run_id) = event.run_id else { continue };
                if terminated.insert((run_id, termination.tool_call_id))
                    && let Some(index) = started.get(&(run_id, termination.tool_call_id))
                {
                    groups[*index].unresolved_calls =
                        groups[*index].unresolved_calls.saturating_sub(1);
                    groups[*index].end = groups[*index].end.max(event.seq);
                }
            }
            EventPayload::ScopedAgentMdLoaded { after_tool, .. } => {
                let Some(run_id) = event.run_id else { continue };
                if let Some(index) = started.get(&(run_id, *after_tool)) {
                    groups[*index].end = groups[*index].end.max(event.seq);
                }
            }
            _ => {}
        }
    }

    groups.sort_by_key(|group| group.start);
    groups.dedup_by_key(|group| group.start);
    let unresolved_from = groups
        .iter()
        .filter(|group| group.unresolved_calls != 0)
        .map(|group| group.start)
        .min();
    let spans = groups
        .iter()
        .filter(|group| group.end > group.start)
        .map(|group| (group.start, group.end))
        .collect::<Vec<_>>();
    groups
        .into_iter()
        .skip(1)
        .filter(|group| unresolved_from.is_none_or(|start| group.start <= start))
        .filter(|group| {
            !spans
                .iter()
                .any(|(start, end)| *start < group.start && group.start <= *end)
        })
        .filter(|group| visible_seqs.contains(&group.start))
        .filter(|group| group.start >= window_start)
        .filter(|group| {
            marker
                .as_ref()
                .is_none_or(|marker| group.start >= marker.before_seq)
        })
        .map(|group| group.start)
        .collect()
}

struct AssembledHistory {
    history: Vec<HistoryTurn>,
    replay_decisions: Vec<ReplayDecision>,
    assistant_prefixes: Vec<AssistantPrefix>,
    file_labels: crate::media::FileLabels,
    scoped_instructions: scoped_agent_md::RenderedScopedRounds,
}

/// The assembled history view for readers, using the same window selection
/// as a request but without request-only model-switch projection.
pub(crate) fn assemble_model_context<E: Borrow<StoredEvent>>(
    events: &[E],
    store: &ArtifactRouter,
    binding: &FrozenModelBinding,
    composed_prompt: &str,
) -> Result<ModelContext, HistoryError> {
    let events = crate::events::event_refs(events);
    model_context(&events, store, binding, composed_prompt, true, false)
}

/// The context a request on `binding` sends. The latest checkpoint's
/// provider window serves when `use_windows` allows it, the window belongs
/// to the binding's adapter, provider, and model, and it restores; the
/// summary serves otherwise. A window alone that cannot serve is
/// [`HistoryError::UnsummarizedNativeCheckpoint`].
pub(crate) fn assemble_model_context_with<E: Borrow<StoredEvent>>(
    events: &[E],
    store: &ArtifactRouter,
    binding: &FrozenModelBinding,
    composed_prompt: &str,
    use_windows: bool,
) -> Result<ModelContext, HistoryError> {
    let events = crate::events::event_refs(events);
    model_context(&events, store, binding, composed_prompt, use_windows, true)
}

fn model_context(
    events: &[&StoredEvent],
    store: &ArtifactRouter,
    binding: &FrozenModelBinding,
    composed_prompt: &str,
    use_windows: bool,
    project_responses_switch: bool,
) -> Result<ModelContext, HistoryError> {
    let summary = || {
        summary_view(
            events,
            store,
            binding,
            composed_prompt,
            project_responses_switch,
        )
    };
    let Some(commit) = latest_checkpoint(events) else {
        return summary();
    };
    if let Some((source_through_seq, native_context)) = usable_window(commit, binding, use_windows)
    {
        let mut selected = selected_checkpoint_events(
            events,
            source_through_seq,
            None,
            false,
            CheckpointSelectionMode::NativeWindow,
            Pins::of(commit),
        );
        let marker = acp::replay_marker(events);
        if let Some(marker) = &marker {
            if latest_summary_checkpoint(events)
                .is_some_and(|(checkpoint, _, _)| marker.seeded_by == Some(checkpoint.seq))
            {
                return summary();
            }
            select_acp_replay(events, &mut selected, marker);
        }
        let assembled = assemble_history_with_replay(
            &selected,
            events,
            store,
            binding,
            composed_prompt,
            Floors::default(),
            ReplayExtras::new(None, marker.as_ref())
                .project_responses_switch(project_responses_switch),
        )?;
        return Ok(ModelContext {
            history: assembled.history,
            native_context: Some(native_context),
            replay_decisions: assembled.replay_decisions,
            assistant_prefixes: assembled.assistant_prefixes,
            file_labels: assembled.file_labels,
            scoped_instructions: assembled.scoped_instructions,
        });
    }
    if matches!(commit.checkpoint, ContextCheckpoint::NativeWindow { .. }) {
        return Err(HistoryError::UnsummarizedNativeCheckpoint);
    }
    summary()
}

/// The window `commit` holds and the last event it covers, when a request
/// on `binding` may carry it.
fn usable_window(
    commit: &cookie_agent_protocol::ContextCheckpointCommit,
    binding: &FrozenModelBinding,
    use_windows: bool,
) -> Option<(u64, OvenNativeContextWindow)> {
    if !use_windows {
        return None;
    }
    let (window, source_through_seq) = match &commit.checkpoint {
        ContextCheckpoint::InternalSummary { native, .. } => {
            let native = native.as_ref()?;
            (&native.window, native.source_through_seq)
        }
        ContextCheckpoint::NativeWindow { window } => {
            (window, commit.boundaries.source_through_seq)
        }
    };
    window.validate_for_binding(binding).ok()?;
    let restored = restore_native_context(window, binding).ok()?;
    Some((source_through_seq, restored))
}

/// The context built on the latest summary, ignoring provider windows: the
/// summary and its recent messages, or the whole log before any summary.
pub(crate) fn assemble_summary_view<E: Borrow<StoredEvent>>(
    events: &[E],
    store: &ArtifactRouter,
    binding: &FrozenModelBinding,
    composed_prompt: &str,
) -> Result<ModelContext, HistoryError> {
    let events = crate::events::event_refs(events);
    summary_view(&events, store, binding, composed_prompt, false)
}

/// The summary view as an outbound native-compaction request. A legacy
/// native-window-only checkpoint may require compacting from the log.
pub(crate) fn assemble_summary_request_view<E: Borrow<StoredEvent>>(
    events: &[E],
    store: &ArtifactRouter,
    binding: &FrozenModelBinding,
    composed_prompt: &str,
) -> Result<ModelContext, HistoryError> {
    let events = crate::events::event_refs(events);
    summary_view(&events, store, binding, composed_prompt, true)
}

fn summary_view(
    events: &[&StoredEvent],
    store: &ArtifactRouter,
    binding: &FrozenModelBinding,
    composed_prompt: &str,
    project_responses_switch: bool,
) -> Result<ModelContext, HistoryError> {
    match latest_summary_checkpoint(events) {
        // What the summary covers sits before the conversation.
        Some((checkpoint, commit, summary)) => summary_context(
            events,
            store,
            binding,
            composed_prompt,
            (
                commit.boundaries.source_through_seq,
                commit.boundaries.recent_from_seq,
            ),
            summary,
            Pins::of(commit),
            Floors::pinning(commit.boundaries.source_through_seq.saturating_add(1)),
            None,
            Some(checkpoint.seq),
            project_responses_switch,
        ),
        None => {
            let marker = acp::replay_marker(events);
            let selected = marker.as_ref().map(|marker| {
                let mut selected = events.to_vec();
                select_acp_replay(events, &mut selected, marker);
                selected
            });
            let assembled = assemble_history_with_replay(
                selected.as_deref().unwrap_or(events),
                events,
                store,
                binding,
                composed_prompt,
                Floors::default(),
                ReplayExtras::new(None, marker.as_ref())
                    .project_responses_switch(project_responses_switch),
            )?;
            Ok(ModelContext {
                history: assembled.history,
                native_context: None,
                replay_decisions: assembled.replay_decisions,
                assistant_prefixes: assembled.assistant_prefixes,
                file_labels: assembled.file_labels,
                scoped_instructions: assembled.scoped_instructions,
            })
        }
    }
}

pub(crate) fn assemble_full_history<E: Borrow<StoredEvent>>(
    events: &[E],
    store: &ArtifactRouter,
    binding: &FrozenModelBinding,
    composed_prompt: &str,
) -> Result<Vec<HistoryTurn>, HistoryError> {
    let events = crate::events::event_refs(events);
    let events = events.as_slice();
    Ok(assemble_history_with_replay(
        events,
        events,
        store,
        binding,
        composed_prompt,
        Floors::default(),
        ReplayExtras {
            retain_acp_reasoning: true,
            ..ReplayExtras::default()
        },
    )?
    .history)
}

/// Context added at assembly time rather than by the selected events.
#[derive(Default)]
struct ReplayExtras<'a> {
    fresh: Option<&'a FreshTurns>,
    acp_summary: Option<(u64, &'a str)>,
    /// Uncompacted history can show ACP's reasoning; native requests cannot replay it.
    retain_acp_reasoning: bool,
    project_responses_switch: bool,
}

impl<'a> ReplayExtras<'a> {
    fn new(fresh: Option<&'a FreshTurns>, marker: Option<&acp::ReplayMarker<'a>>) -> Self {
        Self {
            fresh,
            acp_summary: marker.map(|marker| (marker.before_seq, marker.summary)),
            ..Self::default()
        }
    }

    fn project_responses_switch(mut self, project: bool) -> Self {
        self.project_responses_switch = project;
        self
    }
}

// Message selection must not roll back session-wide replay decisions or pinned context.
// context_events is the full visible snapshot, before checkpoint or summary-prefix filtering.
/// `floors` are checkpoints the log does not hold yet, such as a summary
/// checkpoint being projected, and `fresh` the turns before the conversation
/// such a checkpoint read, in place of the log's.
fn assemble_history_with_replay(
    events: &[&StoredEvent],
    context_events: &[&StoredEvent],
    store: &ArtifactRouter,
    binding: &FrozenModelBinding,
    composed_prompt: &str,
    floors: Floors,
    extras: ReplayExtras<'_>,
) -> Result<AssembledHistory, HistoryError> {
    let ReplayExtras {
        fresh,
        mut acp_summary,
        retain_acp_reasoning,
        project_responses_switch,
    } = extras;
    let mut responses_switch = project_responses_switch
        .then(|| responses_switch::Projection::new(binding))
        .flatten();
    let drop_acp_reasoning = !retain_acp_reasoning
        && binding.selection.model.provider_id().as_str() != ACP_MODEL_PROVIDER;
    // Attachments resolve in the tree of the session whose log this is.
    let store = store.for_session(
        context_events
            .first()
            .or(events.first())
            .map(|event| event.session_id),
    );
    let mut file_labels = crate::media::FileLabels::new();
    // One forward pass gathers everything the main loop looks up by key.
    let mut loaded_skills = Vec::<&str>::new();
    let mut delegation_children = HashMap::new();
    let mut elisions = HashMap::new();
    let mut has_producer_messages = false;
    // The latest cut: reasoning of turns committed at or before it is not
    // replayed (`docs/site/specs/thinking-replay-recovery.md`).
    let mut replay_cut = None::<u64>;
    let boundary = context_boundary(context_events).max(floors.pin);
    let fresh_floor = latest_fresh_checkpoint(context_events).max(floors.fresh);
    let refreshed = latest_refresh(context_events);
    // In-place additions before this are in the turns before the conversation.
    let folded = refreshed.max(fresh_floor);
    for event in context_events {
        if let Some(projection) = &mut responses_switch {
            projection.record(event);
        }
        match &event.payload {
            EventPayload::NativeReplayCut { through_seq, .. } => {
                replay_cut = replay_cut.max(Some(*through_seq));
            }
            EventPayload::SkillLoaded { rendered_body, .. }
                if pinned_skill(event, boundary, fresh_floor) =>
            {
                loaded_skills.push(rendered_body);
            }
            EventPayload::ToolCallLinked {
                tool_call_id,
                child_session_id,
            } => {
                delegation_children.insert((event.run_id, *tool_call_id), *child_session_id);
            }
            EventPayload::ToolOutputElided {
                tool_call_id,
                original_bytes,
                retained,
            } => {
                elisions.insert(*tool_call_id, (*original_bytes, retained));
            }
            EventPayload::ProducerMessageAccepted { .. } => has_producer_messages = true,
            _ => {}
        }
    }
    // Producer messages exist only after an acceptance, so most logs skip the fold.
    let producer_projection = if has_producer_messages {
        GoalProducerProjection::from_events(context_events)
    } else {
        GoalProducerProjection::default()
    };
    let current_run = context_events.iter().rev().find_map(|event| {
        matches!(event.payload, EventPayload::RunStarted { .. })
            .then_some(event.run_id)
            .flatten()
    });
    let producer_admissions = producer_projection
        .messages
        .iter()
        .filter(|message| !message.discarded)
        .filter_map(|message| {
            message
                .admission
                .and_then(|(admission_run, admission_seq)| {
                    (message.consumed || current_run.is_none_or(|run| admission_run == run))
                        .then_some((admission_seq, &message.body))
                })
        })
        .collect::<HashMap<_, _>>();
    let loaded_agent_md = if let Some(fresh) = fresh {
        fresh.agent_md.clone()
    } else {
        let loaded = latest_agent_md_events(context_events)
            .into_iter()
            .filter_map(|event| match &event.payload {
                EventPayload::AgentMdLoaded {
                    entries,
                    attachment,
                    project,
                    user,
                    workspace,
                    ..
                } => Some(AgentMdSource {
                    attachment: attachment.as_str(),
                    project: project.is_some(),
                    user: *user,
                    workspace: workspace.as_ref(),
                    entries,
                }),
                _ => None,
            })
            .collect::<Vec<_>>();
        (!loaded.is_empty()).then(|| agent_md_turn(&loaded))
    };
    let loaded_memory = match fresh {
        Some(fresh) => fresh.memory.clone(),
        None => latest_memory_turn(context_events),
    };
    let tail = CheckpointTail::of(context_events);
    // Scoped deliveries are never pinned; even the kept conversation tail
    // of a checkpoint does not make earlier bodies visible for references.
    let scoped_floor = tail.checkpoint_seq.max(floors.pin);
    let native_context = binding.selection.model.provider_id().as_str() != ACP_MODEL_PROVIDER;
    let native_root_scope = native_context
        && !context_events.iter().any(|event| {
            matches!(
                event.payload,
                EventPayload::SessionCreated {
                    origin: cookie_agent_protocol::SessionOrigin::Delegated { .. },
                    ..
                }
            )
        });
    let mut logical = Vec::<LogicalTurn<'_>>::new();
    let mut submitted = HashMap::<u64, &UserContent>::new();
    let mut pending_model_calls = HashMap::<
        (
            cookie_agent_protocol::RunId,
            &cookie_agent_protocol::ModelCallId,
        ),
        VecDeque<(usize, usize)>,
    >::new();
    let mut engine_calls =
        HashMap::<(cookie_agent_protocol::RunId, ToolCallId), (usize, usize)>::new();
    // Whether the latest announcement since the checkpoint that added groups
    // said they run through `tool_call`, so later ones of its kind skip the
    // instructions it carried.
    let mut announced_added = None::<bool>;

    for envelope in events {
        if let Some((before, summary)) = acp_summary
            && envelope.seq >= before
        {
            logical.push(LogicalTurn::User(user_text(&framed_compaction_summary(
                summary,
            ))));
            acp_summary = None;
        }
        match &envelope.payload {
            EventPayload::DelegatedContextSeeded { turns, .. } => {
                logical.extend(turns.iter().map(|turn| match turn.role {
                    DelegatedContextRole::User => LogicalTurn::User(user_text(&turn.text)),
                    DelegatedContextRole::Assistant => {
                        LogicalTurn::SeedAssistant(Cow::Borrowed(&turn.text))
                    }
                }));
            }
            // Rendered in place, so later bytes never move (deferred tools in
            // cookie, section 7.2). The first request after a checkpoint
            // announces afresh, so earlier announcements are left out.
            EventPayload::DeferredToolsAnnounced { .. } if tail.covers(envelope.seq) => {}
            EventPayload::DeferredToolsAnnounced {
                added,
                removed,
                via_tool_call,
            } => {
                logical.push(LogicalTurn::User(user_text(
                    &crate::deferred_tools::render_announcement(
                        added,
                        removed,
                        // The first of its kind explains it.
                        announced_added != Some(*via_tool_call),
                        *via_tool_call,
                    ),
                )));
                if !added.is_empty() {
                    announced_added = Some(*via_tool_call);
                }
            }
            // Rendered in place, until the next checkpoint or refresh starts
            // a round without the tools it names (session tool groups spec,
            // section 8.2).
            EventPayload::ToolsAvailabilityAnnounced { .. }
                if tail.covers(envelope.seq)
                    || refreshed.is_some_and(|refreshed| envelope.seq <= refreshed) => {}
            EventPayload::ToolsAvailabilityAnnounced {
                unavailable,
                available_again,
            } => {
                logical.push(LogicalTurn::User(user_text(
                    &cookie_agent_protocol::model_text::tools_availability_notice(
                        unavailable,
                        available_again,
                    ),
                )));
            }
            // A skill loaded since the latest checkpoint or refresh, where
            // it was loaded (frozen context spec, section 6.4).
            EventPayload::SkillLoaded { rendered_body, .. }
                if !pinned_skill(envelope, boundary, fresh_floor) =>
            {
                logical.push(LogicalTurn::User(user_text(rendered_body)));
            }
            // A machine attached since the latest refresh or checkpoint that
            // composed the context afresh: its AGENTS.md and its memories
            // where they were recorded (section 6.3). Either reads them again
            // and folds earlier ones into the turns before the conversation.
            EventPayload::AgentMdLoaded {
                entries,
                attachment,
                project,
                user,
                workspace,
                in_place: true,
            } if folded.is_none_or(|folded| envelope.seq > folded) => {
                logical.push(LogicalTurn::User(user_text(&agent_md_turn(&[
                    AgentMdSource {
                        attachment: attachment.as_str(),
                        project: project.is_some(),
                        user: *user,
                        workspace: workspace.as_ref(),
                        entries,
                    },
                ]))));
            }
            EventPayload::MemoryLoaded {
                snapshot,
                in_place: true,
            } if folded.is_none_or(|folded| envelope.seq > folded) => {
                if let Some(turn) = cookie_agent_protocol::model_text::machine_memory_turn(snapshot)
                {
                    logical.push(LogicalTurn::User(user_text(&turn)));
                }
            }
            // As deferred tools are announced (stable prefix spec, section
            // 6.3); the first request after a checkpoint announces afresh.
            EventPayload::PromptBlocksAnnounced { .. } if tail.covers(envelope.seq) => {}
            EventPayload::PromptBlocksAnnounced { blocks } => {
                logical.push(LogicalTurn::User(user_text(
                    &cookie_agent_protocol::model_text::prompt_blocks_announcement(blocks),
                )));
            }
            // Injected messages carry text parts only.
            EventPayload::MessageInjected { role, content } => match role {
                cookie_agent_protocol::ExtensionMessageRole::System => {
                    logical.push(LogicalTurn::System(content.as_plain_text()));
                }
                cookie_agent_protocol::ExtensionMessageRole::User => {
                    logical.push(LogicalTurn::User(user_content(
                        content,
                        store,
                        &mut file_labels,
                    )?));
                }
                cookie_agent_protocol::ExtensionMessageRole::Assistant => {
                    logical.push(LogicalTurn::SeedAssistant(content.as_plain_text()));
                }
                cookie_agent_protocol::ExtensionMessageRole::Tool => {}
            },
            EventPayload::UserInputSubmitted { content } => {
                submitted.insert(envelope.seq, content);
            }
            EventPayload::UserInputApplied { user_input_seq } => {
                if let Some(content) = submitted.remove(user_input_seq) {
                    logical.push(LogicalTurn::User(user_content(
                        content,
                        store,
                        &mut file_labels,
                    )?));
                }
            }
            EventPayload::ProducerMessageAdmitted { .. } => {
                if let Some(body) = producer_admissions.get(&envelope.seq) {
                    logical.push(LogicalTurn::User(user_content(
                        body,
                        store,
                        &mut file_labels,
                    )?));
                }
            }
            EventPayload::ModelTurnCommitted {
                model_turn_seq,
                resolved_model,
                turn,
                prefix_fingerprint,
                ..
            } => {
                let logical_index = logical.len();
                let mut calls = Vec::new();
                let mut tail_dropped = false;
                let in_stream_results = turn
                    .content
                    .iter()
                    .filter_map(|part| match part {
                        PersistedAssistantPart::ToolResult { tool_call_id, .. } => {
                            Some(tool_call_id.as_str())
                        }
                        _ => None,
                    })
                    .collect::<std::collections::HashSet<_>>();
                for (content_index, part) in turn.content.iter().enumerate() {
                    if let PersistedAssistantPart::ToolCall {
                        id,
                        name,
                        provider_item_id,
                        ..
                    } = part
                    {
                        let call_index = calls.len();
                        let in_stream_result = in_stream_results.contains(id.as_str());
                        calls.push(CallRecord {
                            model_call_id: id,
                            provider_item_id: provider_item_id.as_ref(),
                            content_index,
                            exact_owner: false,
                            result_seq: None,
                            engine_call_id: None,
                            result: None,
                            additional_messages: &[],
                            scoped_instructions: Vec::new(),
                            in_stream_result,
                        });
                        // A call that never gets its result is dropped.
                        let dropped =
                            !in_stream_result && tail.drops_call(envelope.seq, name.as_str());
                        tail_dropped |= dropped;
                        if !in_stream_result
                            && !dropped
                            && let Some(run_id) = envelope.run_id
                        {
                            pending_model_calls
                                .entry((run_id, id))
                                .or_default()
                                .push_back((logical_index, call_index));
                        }
                    }
                }
                logical.push(LogicalTurn::Assistant(Box::new(AssistantRecord {
                    turn: std::borrow::Cow::Borrowed(turn),
                    run_id: envelope.run_id,
                    model_turn_seq: *model_turn_seq,
                    resolved_model,
                    calls,
                    // A turn that an interrupt cut off is annotated for the next
                    // request only: the durable event stays a faithful record of
                    // what the model produced, while the marker tells the model
                    // that the fragment it sees was not its own ending. Only the
                    // engine's salvage commits `Aborted`; a provider-reported
                    // `Cancelled` finish is the provider's ending, not an
                    // interrupt.
                    interrupted: turn.finish_reason == ModelFinishReason::Aborted,
                    reasoning_cut: replay_cut.is_some_and(|cut| envelope.seq <= cut),
                    tail_dropped,
                    prefix: AssistantPrefix {
                        seq: envelope.seq,
                        fingerprint: prefix_fingerprint.clone(),
                    },
                })));
            }
            EventPayload::ToolCallStarted { start } => {
                let Some(run_id) = envelope.run_id else {
                    continue;
                };
                let occurrence = pending_model_calls
                    .get_mut(&(run_id, &start.owner.model_call_id))
                    .and_then(VecDeque::pop_front);
                if let Some((logical_index, call_index)) = occurrence {
                    let LogicalTurn::Assistant(assistant) = &mut logical[logical_index] else {
                        return Err(HistoryError::Corrupt(
                            "tool call mapped to a non-assistant turn".into(),
                        ));
                    };
                    let call = &mut assistant.calls[call_index];
                    call.engine_call_id = Some(start.tool_call_id);
                    call.exact_owner = start.owner.model_turn_seq == assistant.model_turn_seq
                        && start.owner.content_index as usize == call.content_index
                        && start.owner.provider_item_id.as_ref() == call.provider_item_id
                        && !engine_calls.contains_key(&(run_id, start.tool_call_id));
                    if let Some((prior_turn, prior_call)) = engine_calls
                        .insert((run_id, start.tool_call_id), (logical_index, call_index))
                        && let LogicalTurn::Assistant(prior) = &mut logical[prior_turn]
                    {
                        prior.calls[prior_call].exact_owner = false;
                    }
                }
            }
            EventPayload::ScopedAgentMdLoaded {
                after_tool,
                delivery,
            } if native_root_scope && scoped_floor.is_none_or(|floor| envelope.seq > floor) => {
                if let Some(run_id) = envelope.run_id
                    && let Some(&(logical_index, call_index)) =
                        engine_calls.get(&(run_id, *after_tool))
                    && let LogicalTurn::Assistant(assistant) = &mut logical[logical_index]
                    && assistant.calls[call_index].result.is_some()
                {
                    assistant.calls[call_index]
                        .scoped_instructions
                        .push((envelope.seq, delivery));
                }
            }
            EventPayload::ToolCallTerminated { termination }
                if termination.outcome == ToolTerminationOutcome::Completed
                    || termination
                        .result
                        .as_ref()
                        .and_then(|result| result.retained_output.as_ref())
                        .is_some_and(|output| output.incomplete)
                    // Opt-out pages have no retained_output. Only the commit boundary's
                    // finalized-result reason admits them after cancellation.
                    || (termination.outcome == ToolTerminationOutcome::Cancelled
                        && termination.result.is_some()
                        && termination.error.as_ref().is_some_and(|error| {
                            error.code.as_str() == crate::runtime::CANCELLED_AFTER_COMPLETION
                        }))
                    || (termination.outcome == ToolTerminationOutcome::Cancelled
                        && termination
                            .result
                            .as_ref()
                            .zip(
                                delegation_children
                                    .get(&(envelope.run_id, termination.tool_call_id)),
                            )
                            .is_some_and(|(result, child)| {
                                crate::delegation_api::delegate_result_matches_child(result, *child)
                            })) =>
            {
                if let Some(result) = &termination.result {
                    let (mut result_part, additional_messages) =
                        if let Some((original_bytes, retained)) =
                            elisions.get(&termination.tool_call_id)
                        {
                            (
                                ToolResultPart::new(
                                    String::new(),
                                    ToolContent::Text(tool_output_elision_marker(
                                        retained_artifact_id(retained)?,
                                        *original_bytes,
                                        result.additional_messages.len(),
                                    )),
                                ),
                                &[][..],
                            )
                        } else {
                            (
                                tool_result_part(result, store)?,
                                result.additional_messages.as_slice(),
                            )
                        };
                    result_part.is_error = termination.outcome != ToolTerminationOutcome::Completed;
                    if let Some(error) = &termination.error {
                        match &mut result_part.content {
                            ToolContent::Mixed(values) => {
                                values.push(ContentValue::Text(error.message.to_string()))
                            }
                            ToolContent::Text(text) => {
                                text.push('\n');
                                text.push_str(error.message.as_str());
                            }
                            _ => {}
                        }
                    }
                    attach_result(
                        &mut logical,
                        &engine_calls,
                        envelope,
                        termination,
                        result_part,
                        additional_messages,
                    )?;
                }
            }
            EventPayload::ToolCallTerminated { termination } => {
                let message = termination
                    .error
                    .as_ref()
                    .map_or("tool failed", |error| error.message.as_str());
                let (content, metadata) = if let Some(denied) = denied_failure(message) {
                    let visible_reason = denied.feedback.as_ref().map_or_else(
                        || denied.reason.clone(),
                        |feedback| format!("{}: {feedback}", denied.reason),
                    );
                    let mut metadata = BTreeMap::from([
                        (
                            "denial_source".into(),
                            serde_json::Value::String(denied.source),
                        ),
                        (
                            "denial_reason".into(),
                            serde_json::Value::String(denied.reason),
                        ),
                    ]);
                    if let Some(feedback) = denied.feedback {
                        metadata.insert("feedback".into(), serde_json::Value::String(feedback));
                    }
                    (
                        ToolContent::Denied {
                            reason: Some(visible_reason),
                        },
                        Some(metadata),
                    )
                } else {
                    (ToolContent::Text(message.to_owned()), None)
                };
                attach_result(
                    &mut logical,
                    &engine_calls,
                    envelope,
                    termination,
                    ToolResultPart {
                        tool_call_id: String::new(),
                        content,
                        is_error: true,
                        metadata,
                    },
                    &[],
                )?;
            }
            _ => {}
        }
    }

    if let Some((_, summary)) = acp_summary {
        logical.push(LogicalTurn::User(user_text(&framed_compaction_summary(
            summary,
        ))));
    }
    let mut history = vec![HistoryTurn::system(SystemMessage::new(vec![
        SystemPart::Text(TextPart::new(composed_prompt)),
    ]))];
    if let Some(agent_md) = loaded_agent_md {
        history.push(HistoryTurn::user(user_text(&agent_md)));
    }
    if let Some(memory) = loaded_memory {
        history.push(HistoryTurn::user(user_text(&memory)));
    }
    history.extend(
        loaded_skills
            .into_iter()
            .map(|body| HistoryTurn::user(user_text(body))),
    );
    let mut replay_decisions = Vec::new();
    let mut assistant_prefixes = Vec::new();
    let mut scoped = scoped_agent_md::VisibleScopedAgentMd::default();
    for turn in logical {
        match turn {
            LogicalTurn::System(text) => {
                let Some(HistoryTurn::System(message)) = history.first_mut() else {
                    unreachable!("assembled history starts with a system message")
                };
                message.content.push(SystemPart::Text(TextPart::new(text)));
            }
            LogicalTurn::User(user) => history.push(HistoryTurn::user(user)),
            LogicalTurn::SeedAssistant(text) => {
                history.push(HistoryTurn::assistant(CompletedTurn::new(
                    AssistantMessage::new(vec![AssistantPart::Text(TextPart::new(text))]),
                    Finish::new(oven_sdk::Usage::default(), FinishReason::Stop),
                )));
                assistant_prefixes.push(AssistantPrefix::default());
            }
            LogicalTurn::Assistant(mut assistant) => {
                // Check the original call/result set before normal history has a
                // chance to prune unanswered calls or recovery cuts omit reasoning.
                let projected = if let Some(projection) = &responses_switch {
                    projection.restore(&assistant, store)?
                } else {
                    None
                };
                let retained = assistant
                    .calls
                    .iter()
                    .filter(|call| call.in_stream_result || call.result.is_some())
                    .map(|call| call.model_call_id.as_str())
                    .collect::<std::collections::HashSet<_>>();
                let original_call_count = assistant.calls.len();
                let keep = |part: &PersistedAssistantPart| match part {
                    PersistedAssistantPart::ToolCall { id, .. } => retained.contains(id.as_str()),
                    PersistedAssistantPart::ToolApproval { tool_call_id, .. } => {
                        retained.contains(tool_call_id.as_str())
                    }
                    _ => true,
                };
                if !assistant.turn.content.iter().all(keep) {
                    assistant.turn.to_mut().content.retain(keep);
                }
                // A turn the checkpoint tail left only reasoning goes too.
                if assistant.tail_dropped
                    && !assistant.turn.content.iter().any(|part| {
                        matches!(
                            part,
                            PersistedAssistantPart::Text { .. }
                                | PersistedAssistantPart::ToolCall { .. }
                        )
                    })
                {
                    assistant.turn.to_mut().content.clear();
                }
                // ACP's recorded thoughts have no native provider replay state,
                // even if the outgoing agent used the same underlying model.
                let from_acp = assistant
                    .resolved_model
                    .selection
                    .model
                    .provider_id()
                    .as_str()
                    == ACP_MODEL_PROVIDER;
                let omit_reasoning =
                    (assistant.reasoning_cut || (drop_acp_reasoning && from_acp))
                        && (assistant.turn.native_replay.is_some()
                            || assistant.turn.content.iter().any(|part| {
                                matches!(part, PersistedAssistantPart::Reasoning { .. })
                            }));
                if omit_reasoning {
                    let turn = assistant.turn.to_mut();
                    turn.native_replay = None;
                    turn.content
                        .retain(|part| !matches!(part, PersistedAssistantPart::Reasoning { .. }));
                }
                // An interrupt's salvage has no native artifact, so its
                // reasoning never carries the provider's state (Anthropic's
                // signature arrives only when the block ends). An adapter that
                // replays reasoning from the artifact would drop it with a
                // warning on every later request, so it goes here. The durable
                // event keeps it for the transcript.
                if assistant.interrupted
                    && assistant.turn.native_replay.is_none()
                    && assistant
                        .turn
                        .content
                        .iter()
                        .any(|part| matches!(part, PersistedAssistantPart::Reasoning { .. }))
                {
                    assistant
                        .turn
                        .to_mut()
                        .content
                        .retain(|part| !matches!(part, PersistedAssistantPart::Reasoning { .. }));
                }
                // After deliberately omitting reasoning, send the remaining
                // turn as normalized history without a replay warning
                // (frozen context spec, section 7.1).
                let forced_disposition = if projected.is_some() {
                    Some(ReplayDisposition::DiscardedForeignModelSelection {
                        found: assistant.resolved_model.selection.clone(),
                        expected: binding.selection.clone(),
                    })
                } else if omit_reasoning {
                    Some(ReplayDisposition::ReconstructedNormalizedHistory)
                } else if retained.len() != original_call_count
                    && assistant.turn.native_replay.is_some()
                {
                    assistant.turn.to_mut().native_replay = None;
                    Some(ReplayDisposition::DiscardedInvalidPayload {
                        reason: safe_replay_reason(
                            "native replay was discarded because normalized tool-call history changed",
                        ),
                    })
                } else {
                    None
                };
                let restored = if let Some(projected) = projected {
                    Some((projected, None))
                } else if assistant.turn.content.is_empty() {
                    None
                } else {
                    Some(restore_turn_with_store(
                        &assistant.turn,
                        assistant.resolved_model,
                        store,
                        binding,
                    )?)
                };
                // `restore_turn_with_store` drops provider reasoning the target
                // cannot replay, and a salvage loses its reasoning above, so a
                // turn can restore to an empty message. Judge emptiness after
                // restore so neither an empty assistant turn nor its interrupt
                // marker reaches history.
                let has_content = restored
                    .as_ref()
                    .is_some_and(|(restored, _)| !restored.message.content.is_empty());
                if let Some((restored, disposition)) = restored
                    && has_content
                {
                    let history_index = history.len() as u64;
                    if let Some(disposition) = forced_disposition.or(disposition) {
                        replay_decisions.push(ReplayDecision {
                            history_index,
                            disposition,
                        });
                    }
                    history.push(HistoryTurn::assistant(restored));
                    assistant_prefixes.push(assistant.prefix.clone());
                }
                let mut results = assistant
                    .calls
                    .into_iter()
                    .filter_map(|call| {
                        call.result.map(|result| {
                            (result, call.additional_messages, call.scoped_instructions)
                        })
                    })
                    .collect::<Vec<_>>();
                if !results.is_empty() {
                    if !has_content {
                        return Err(HistoryError::Corrupt(
                            "tool result has no retained assistant call".into(),
                        ));
                    }
                    let call_order = assistant
                        .turn
                        .content
                        .iter()
                        .enumerate()
                        .filter_map(|(index, part)| match part {
                            PersistedAssistantPart::ToolCall { id, .. } => {
                                Some((id.as_str(), index))
                            }
                            _ => None,
                        })
                        .collect::<HashMap<_, _>>();
                    results.sort_by_key(|(result, _, _)| {
                        call_order
                            .get(result.tool_call_id.as_str())
                            .copied()
                            .unwrap_or(usize::MAX)
                    });
                    let mut additional_messages = Vec::new();
                    let mut scoped_instructions = Vec::new();
                    let results = results
                        .into_iter()
                        .map(|(result, messages, instructions)| {
                            additional_messages.extend(messages);
                            scoped_instructions.extend(instructions);
                            result
                        })
                        .collect();
                    history.push(HistoryTurn::tool(ToolMessage::new(results)));
                    for message in additional_messages {
                        append_tool_emitted_message(&mut history, message, store)?;
                    }
                    scoped_instructions.sort_unstable_by_key(|(seq, _)| *seq);
                    if let Some(reminder) = scoped.reminder(
                        scoped_instructions
                            .into_iter()
                            .map(|(_, delivery)| delivery),
                    ) {
                        history.push(HistoryTurn::user(user_text(&reminder)));
                    }
                }
                // A turn an interrupt cut off is annotated right after it is
                // restored: the marker tells the next request that the fragment
                // it sees was not the model's own ending. It is placed after the
                // turn's own tool results so it never splits a call from its
                // result, and is skipped entirely when restore emptied the turn.
                if has_content && assistant.interrupted {
                    history.push(HistoryTurn::user(user_text(INTERRUPTED_TURN_MARKER)));
                }
            }
        }
    }
    wire_safe_call_ids(&mut history);
    Ok(AssembledHistory {
        history,
        replay_decisions,
        assistant_prefixes,
        file_labels,
        scoped_instructions: scoped.into_rounds(),
    })
}

/// `id` with every character outside `[A-Za-z0-9_-]` replaced by `_`: the
/// call IDs Anthropic accepts, and so the ones every provider does.
pub(crate) fn wire_safe_call_id(id: &str) -> String {
    id.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

/// Rewrites the call IDs in `history` that a provider would refuse: an ACP
/// agent's turns keep that agent's IDs, and older sessions hold cookie's own
/// `cookie:<id>` and `<id>'` ones, which fail Anthropic's
/// `^[a-zA-Z0-9_-]+$` once another agent takes the session over. A call, its
/// result and its approval map alike; a rewritten ID that meets one already
/// in use gets a `_<n>` suffix. IDs that are already safe are left as they
/// are, so a provider's own turns replay unchanged.
fn wire_safe_call_ids(history: &mut [HistoryTurn]) {
    let is_safe = |id: &str| {
        !id.is_empty()
            && id.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
            })
    };
    let mut ids = Vec::<&str>::new();
    for turn in history.iter() {
        match turn {
            HistoryTurn::Assistant(turn) => {
                for part in &turn.message.content {
                    match part {
                        AssistantPart::ToolCall(call) => ids.push(&call.id),
                        AssistantPart::ToolResult(result) => ids.push(&result.tool_call_id),
                        AssistantPart::ToolApproval(approval) => ids.push(&approval.tool_call_id),
                        _ => {}
                    }
                }
            }
            HistoryTurn::Tool(message) => {
                ids.extend(
                    message
                        .results
                        .iter()
                        .map(|result| result.tool_call_id.as_str()),
                );
            }
            HistoryTurn::System(_) | HistoryTurn::User(_) => {}
        }
    }
    if ids.iter().all(|id| is_safe(id)) {
        return;
    }
    let mut taken = ids
        .iter()
        .filter(|id| is_safe(id))
        .map(|id| (*id).to_owned())
        .collect::<HashSet<_>>();
    let mut renamed = HashMap::<String, String>::new();
    for id in ids.iter().filter(|id| !is_safe(id)) {
        if renamed.contains_key(*id) {
            continue;
        }
        let base = match wire_safe_call_id(id) {
            base if base.is_empty() => "call".to_owned(),
            base => base,
        };
        let mut candidate = base.clone();
        let mut reuse = 1;
        while !taken.insert(candidate.clone()) {
            reuse += 1;
            candidate = format!("{base}_{reuse}");
        }
        renamed.insert((*id).to_owned(), candidate);
    }
    let rename = |id: &mut String| {
        if let Some(safe) = renamed.get(id.as_str()) {
            id.clone_from(safe);
        }
    };
    for turn in history.iter_mut() {
        match turn {
            HistoryTurn::Assistant(turn) => {
                for part in &mut turn.message.content {
                    match part {
                        AssistantPart::ToolCall(call) => rename(&mut call.id),
                        AssistantPart::ToolResult(result) => rename(&mut result.tool_call_id),
                        AssistantPart::ToolApproval(approval) => rename(&mut approval.tool_call_id),
                        _ => {}
                    }
                }
            }
            HistoryTurn::Tool(message) => {
                for result in &mut message.results {
                    rename(&mut result.tool_call_id);
                }
            }
            HistoryTurn::System(_) | HistoryTurn::User(_) => {}
        }
    }
}

/// The current `AGENTS.md` context: the latest run's `agent_md_loaded`
/// events, the latest one per attachment and the project's, in log order;
/// after a checkpoint that composed the context afresh in that run, those it
/// recorded.
pub(crate) fn latest_agent_md_events<'a>(events: &[&'a StoredEvent]) -> Vec<&'a StoredEvent> {
    crate::events::model_context::current_agent_md_positions(events)
        .into_iter()
        .map(|position| events[position])
        .collect()
}

/// The `agent_md_loaded` records of machines attached in place that render
/// where they were recorded: those after the latest refresh or checkpoint that
/// composed the context afresh (frozen context spec, section 6.3).
pub(crate) fn unfolded_in_place_agent_md<'a>(events: &[&'a StoredEvent]) -> Vec<&'a StoredEvent> {
    let folded = latest_refresh(events).max(latest_fresh_checkpoint(events));
    events
        .iter()
        .copied()
        .filter(|event| folded.is_none_or(|folded| event.seq > folded))
        .filter(|event| {
            matches!(
                event.payload,
                EventPayload::AgentMdLoaded { in_place: true, .. }
            )
        })
        .collect()
}

/// The latest `memory_loaded` of the log, empty or not.
fn latest_memory_event<'a>(events: &[&'a StoredEvent]) -> Option<&'a StoredEvent> {
    crate::events::model_context::latest_memory_position(events).map(|position| events[position])
}

/// The memory turn of the latest `memory_loaded`, placed after `AGENTS.md`
/// and pinned through compaction; none when the latest snapshot is empty
/// (`docs/site/specs/memory.md` section 7.3).
fn latest_memory_turn(events: &[&StoredEvent]) -> Option<String> {
    match &latest_memory_event(events)?.payload {
        EventPayload::MemoryLoaded { snapshot, .. } => {
            crate::memory::render::snapshot_turn(snapshot)
        }
        _ => None,
    }
}

/// The `AGENTS.md` turn of what a checkpoint read, as the records it writes
/// will render; none when no attachment has a file.
pub(crate) fn fresh_agent_md_turn(
    loaded: &[crate::runtime::agent_md::AttachmentAgentMd],
) -> Option<String> {
    let loaded = loaded
        .iter()
        .filter(|loaded| !loaded.entries.is_empty())
        .map(|loaded| AgentMdSource {
            attachment: loaded.attachment.as_str(),
            project: loaded.project.is_some(),
            user: loaded.user,
            workspace: loaded.workspace.as_ref(),
            entries: &loaded.entries,
        })
        .collect::<Vec<_>>();
    (!loaded.is_empty()).then(|| agent_md_turn(&loaded))
}

/// The system prompt a request of the latest run of `events` carries, with
/// its fingerprint: the run's latest `system_prompt_composed`, which a
/// checkpoint inside the run composed afresh, or `started`, the prompt and
/// fingerprint its `run_started` froze, when it recorded none
/// (`docs/site/specs/forever-sessions.md` section 5.2).
pub(crate) fn prompt_in_force<'a>(
    events: &'a [std::sync::Arc<StoredEvent>],
    started: (&'a str, &'a cookie_agent_protocol::Sha256Digest),
) -> (&'a str, &'a cookie_agent_protocol::Sha256Digest) {
    match crate::events::model_context::latest_composed_prompt(events).map(|event| &event.payload) {
        Some(EventPayload::SystemPromptComposed {
            composed_prompt,
            prompt_fingerprint,
            ..
        }) => (composed_prompt, prompt_fingerprint),
        _ => started,
    }
}

/// Test-only: what a request assembles from `selected`, a log's model context
/// ([`crate::events::EventLog::model_context_events`]), is what it assembles
/// from `whole`, the log through the same record: the context with and
/// without provider windows, the summary view, the candidates for a kept tail
/// and the views a compaction projects from them, the summarizer's input, and
/// what a checkpoint keeps (`docs/site/specs/forever-sessions.md` section
/// 5.3).
#[cfg(test)]
pub(crate) fn assert_assembles_as_whole(
    selected: &[std::sync::Arc<StoredEvent>],
    whole: &[std::sync::Arc<StoredEvent>],
    store: &ArtifactRouter,
    binding: &FrozenModelBinding,
    composed_prompt: &str,
) {
    fn same<T: PartialEq + std::fmt::Debug>(
        what: &str,
        selected: Result<T, HistoryError>,
        whole: Result<T, HistoryError>,
    ) {
        match (selected, whole) {
            (Ok(selected), Ok(whole)) => assert!(
                selected == whole,
                "{what} differs from the whole log's:\nselected: {selected:#?}\nwhole: {whole:#?}"
            ),
            (Err(selected), Err(whole)) => {
                assert_eq!(selected.to_string(), whole.to_string(), "{what}");
            }
            (selected, whole) => panic!(
                "{what}: from the model context {:?}, from the whole log {:?}",
                selected.err().map(|error| error.to_string()),
                whole.err().map(|error| error.to_string())
            ),
        }
    }
    // The prompt a request carries is the log's too: one a checkpoint inside
    // the run composed, or the run's own.
    let fingerprint = cookie_agent_protocol::Sha256Digest::of_bytes(composed_prompt.as_bytes());
    let (selected_prompt, _) = prompt_in_force(selected, (composed_prompt, &fingerprint));
    let (whole_prompt, _) = prompt_in_force(whole, (composed_prompt, &fingerprint));
    assert_eq!(selected_prompt, whole_prompt, "the system prompt in force");
    for use_windows in [true, false] {
        same(
            "the request's context",
            assemble_model_context_with(selected, store, binding, selected_prompt, use_windows),
            assemble_model_context_with(whole, store, binding, whole_prompt, use_windows),
        );
    }
    let summary_request =
        |events| assemble_summary_request_view(events, store, binding, composed_prompt);
    same(
        "the summary request view",
        summary_request(selected),
        summary_request(whole),
    );
    let summary_view = |events| assemble_summary_view(events, store, binding, composed_prompt);
    same(
        "the summary view",
        summary_view(selected),
        summary_view(whole),
    );
    let candidates = compaction_tail_candidates(selected);
    assert_eq!(
        candidates,
        compaction_tail_candidates(whole),
        "the candidates for a kept tail"
    );
    if let Ok(context) = summary_view(whole) {
        assert_eq!(
            checkpoint_retained_history(&context.history, selected, None, None),
            checkpoint_retained_history(&context.history, whole, None, None),
            "what a checkpoint keeps"
        );
    }
    let tip = whole.last().map_or(0, |event| event.seq);
    let mut tails = vec![None];
    tails.extend(candidates.first().map(|seq| Some(*seq)));
    tails.extend(candidates.last().map(|seq| Some(*seq)));
    let fresh = FreshTurns {
        agent_md: Some("fresh AGENTS.md".into()),
        memory: None,
    };
    for recent_from in tails {
        for fresh in [None, Some(&fresh)] {
            let project = |events| {
                project_summary_context(
                    events,
                    store,
                    binding,
                    composed_prompt,
                    tip,
                    recent_from,
                    "summary",
                    fresh,
                )
            };
            same("a projected checkpoint", project(selected), project(whole));
        }
        let prefix = |events| {
            compaction_prefix_history(events, store, binding, composed_prompt, recent_from)
        };
        same("the summarizer's input", prefix(selected), prefix(whole));
    }
}

fn attach_result<'a>(
    logical: &mut [LogicalTurn<'a>],
    engine_calls: &HashMap<(cookie_agent_protocol::RunId, ToolCallId), (usize, usize)>,
    event: &StoredEvent,
    termination: &cookie_agent_protocol::ToolCallTermination,
    mut result: ToolResultPart,
    additional_messages: &'a [ToolEmittedMessage],
) -> Result<(), HistoryError> {
    let Some(run_id) = event.run_id else {
        return Ok(());
    };
    let Some(&(logical_index, call_index)) = engine_calls.get(&(run_id, termination.tool_call_id))
    else {
        return Ok(());
    };
    let LogicalTurn::Assistant(assistant) = &mut logical[logical_index] else {
        return Err(HistoryError::Corrupt(
            "tool result mapped to a non-assistant turn".into(),
        ));
    };
    let call = &mut assistant.calls[call_index];
    result.tool_call_id = call.model_call_id.to_string();
    call.result_seq = (call.result.is_none()
        && termination.owner.model_turn_seq == assistant.model_turn_seq
        && termination.owner.content_index as usize == call.content_index
        && termination.owner.model_call_id == *call.model_call_id
        && termination.owner.provider_item_id.as_ref() == call.provider_item_id
        && termination.outcome == ToolTerminationOutcome::Completed
        && termination.result.as_ref().is_some_and(|result| {
            result
                .retained_output
                .as_ref()
                .is_none_or(|output| !output.incomplete)
        }))
    .then_some(event.seq);
    call.result = Some(result);
    call.additional_messages = additional_messages;
    Ok(())
}

fn append_tool_emitted_message(
    history: &mut Vec<HistoryTurn>,
    message: &ToolEmittedMessage,
    store: SessionArtifacts<'_>,
) -> Result<(), HistoryError> {
    let mut content = Vec::with_capacity(
        message.content.len() + usize::from(message.role == ToolEmittedMessageRole::System),
    );
    if message.role == ToolEmittedMessageRole::System {
        content.push(InputPart::Text(TextPart::new(
            TOOL_EMITTED_SYSTEM_USER_MARKER,
        )));
    }
    content.extend(
        message
            .content
            .iter()
            .map(|part| match part {
                ToolEmittedContent::Text(text) => Ok(InputPart::Text(TextPart::new(text))),
                ToolEmittedContent::File(attachment) => {
                    attachment_file(attachment, store).map(|file| match file {
                        Ok(file) => InputPart::File(file),
                        Err(note) => InputPart::Text(TextPart::new(note)),
                    })
                }
            })
            .collect::<Result<Vec<_>, _>>()?,
    );
    history.push(HistoryTurn::user(UserMessage::new(content)));
    Ok(())
}

fn user_text(input: &str) -> UserMessage {
    UserMessage::new(vec![InputPart::Text(TextPart::new(input))])
}

/// A stored user input for a live request. Text parts stay as they are, and
/// each file part becomes its label
/// ([`cookie_agent_protocol::model_text::user_file_label`]), which names it
/// for `read_artifact` and `transfer`, then the file from the tree's store
/// the way tool-emitted user messages do, with the same note standing in
/// for a missing artifact. A `file` upload is its label alone. Each label
/// ends as though the request carried what follows it, and `labels` gains
/// what [`crate::media::settle_file_labels`] ends it by once the request's
/// media are fitted. A part of a kind this build does not know never
/// reaches a model.
fn user_content(
    content: &UserContent,
    store: SessionArtifacts<'_>,
    labels: &mut crate::media::FileLabels,
) -> Result<UserMessage, HistoryError> {
    use crate::media::{FileContent, FileFacts, FileTools};
    use cookie_agent_protocol::model_text::{FileLabelEnding, user_file_label_head};
    let mut parts = Vec::new();
    for part in content.parts() {
        match part {
            Open::Known(UserContentPart::Text { text }) => {
                parts.push(InputPart::Text(TextPart::new(text)));
            }
            Open::Known(UserContentPart::File { artifact }) => {
                let attachment = user_file_attachment(artifact)?;
                let (content, file) =
                    if artifact.media_type == cookie_agent_protocol::FILE_UPLOAD_MEDIA_TYPE {
                        (uploaded_file_content(&attachment, store)?, None)
                    } else {
                        match attachment_file(&attachment, store)? {
                            Ok(file) => {
                                let content = if artifact.media_type
                                    == cookie_agent_protocol::media_sniff::TEXT_MEDIA_TYPE
                                {
                                    FileContent::Text
                                } else {
                                    FileContent::Media(artifact.media_type.clone())
                                };
                                (content, Some(InputPart::File(file)))
                            }
                            Err(note) => (
                                FileContent::Missing,
                                Some(InputPart::Text(TextPart::new(note))),
                            ),
                        }
                    };
                let facts = FileFacts {
                    byte_length: artifact.byte_length,
                    content,
                };
                let head = user_file_label_head(artifact);
                let ending = if matches!(file, Some(InputPart::File(_))) {
                    FileLabelEnding::IncludedBelow
                } else {
                    // Without a request yet, as though it offered both tools.
                    let tools = FileTools {
                        read_artifact: true,
                        transfer: true,
                    };
                    crate::media::missing_file_ending(&facts, &[], tools)
                };
                parts.push(InputPart::Text(TextPart::new(format!(
                    "{head} · {}]",
                    ending.text()
                ))));
                parts.extend(file);
                labels.insert(head, facts);
            }
            Open::Unknown { .. } => {}
        }
    }
    Ok(UserMessage::new(parts))
}

/// What a `file` upload's stored copy holds, recognized from its head as
/// `artifact.read` recognizes a blob.
fn uploaded_file_content(
    attachment: &ToolAttachment,
    store: SessionArtifacts<'_>,
) -> Result<crate::media::FileContent, HistoryError> {
    use crate::media::FileContent;
    let bytes = match store.read_verified_attachment(attachment) {
        Ok(bytes) => bytes,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
            ) =>
        {
            return Ok(FileContent::Missing);
        }
        Err(error) => return Err(error.into()),
    };
    Ok(crate::media::sniffed_content(&bytes, bytes.len() as u64))
}

/// A user file part as the attachment the artifact store reads.
fn user_file_attachment(artifact: &ArtifactRef) -> Result<ToolAttachment, HistoryError> {
    let corrupt = |error: &dyn std::fmt::Display| HistoryError::Corrupt(error.to_string());
    Ok(ToolAttachment {
        mime_type: cookie_agent_protocol::MimeType::new(artifact.media_type.clone())
            .map_err(|error| corrupt(&error))?,
        filename: artifact.filename.clone(),
        byte_length: artifact.byte_length,
        sha256: Sha256Digest::new(artifact.sha256.clone()).map_err(|error| corrupt(&error))?,
        reference: ArtifactReference {
            uri: format!("artifact://sha256/{}", artifact.sha256),
        },
    })
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DeniedToolFailure {
    kind: String,
    source: String,
    reason: String,
    feedback: Option<String>,
}

fn denied_failure(message: &str) -> Option<DeniedToolFailure> {
    serde_json::from_str::<DeniedToolFailure>(message)
        .ok()
        .filter(|denied| denied.kind == "tool_denied")
}

/// The text the model sees for `result` as a tool result: its output, then
/// its title and metadata as JSON. Attachments, which only a tool result can
/// carry, are named by reference. Background results wrap this text, so a
/// detached call reports exactly what its foreground result would have said.
pub(crate) fn tool_result_text(result: &PersistedToolResult) -> String {
    let mut text = result.output.trim_end().to_owned();
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(
        &serde_json::json!({
            "title": result.title,
            "metadata": result.metadata,
        })
        .to_string(),
    );
    for attachment in &result.attachments {
        text.push_str(&format!("\n[attachment {}]", attachment.reference.uri));
    }
    text
}

fn tool_result_part(
    result: &PersistedToolResult,
    store: SessionArtifacts<'_>,
) -> Result<ToolResultPart, HistoryError> {
    if !result.loaded_tools.is_empty() {
        // Oven encodes the load natively, or sends the output as text.
        return Ok(ToolResultPart::new(
            String::new(),
            ToolContent::LoadTools {
                names: result.loaded_tools.clone(),
                text: result.output.clone(),
            },
        ));
    }
    let mut values = vec![
        ContentValue::Text(result.output.clone()),
        ContentValue::Json(serde_json::json!({
            "title": result.title,
            "metadata": result.metadata,
        })),
    ];
    for attachment in &result.attachments {
        values.push(match attachment_file(attachment, store)? {
            Ok(file) => ContentValue::File(file),
            Err(note) => ContentValue::Text(note),
        });
    }
    Ok(ToolResultPart::new(
        String::new(),
        ToolContent::Mixed(values),
    ))
}

/// A stored file for a live request, or the note that stands in for it when
/// its artifact is missing or damaged — artifacts are written without fsync,
/// so a crash can lose one that a durable event already references.
fn attachment_file(
    attachment: &ToolAttachment,
    store: SessionArtifacts<'_>,
) -> Result<Result<FilePart, String>, HistoryError> {
    match store.read_verified_attachment(attachment) {
        Ok(bytes) => Ok(Ok(FilePart {
            media_type: attachment.mime_type.to_string(),
            filename: attachment.filename.clone(),
            source: FileSource::Bytes(bytes),
            metadata: None,
        })),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
            ) =>
        {
            Ok(Err(format!(
                "[{} ({}) is unavailable: its stored copy is missing or damaged]",
                attachment.filename.as_deref().unwrap_or("file"),
                attachment.mime_type
            )))
        }
        Err(error) => Err(error.into()),
    }
}

fn persist_assistant_part(
    part: AssistantPart,
    store: &ArtifactRouter,
    session: SessionId,
    warnings: &mut Vec<SafeErrorMessage>,
) -> Result<PersistedAssistantPart, HistoryError> {
    Ok(match part {
        AssistantPart::Text(part) => PersistedAssistantPart::Text {
            text: part.text,
            metadata: part.metadata,
        },
        AssistantPart::Reasoning(part) => PersistedAssistantPart::Reasoning {
            text: part.text,
            metadata: part.metadata,
        },
        AssistantPart::ToolCall(part) => PersistedAssistantPart::ToolCall {
            id: cookie_agent_protocol::ModelCallId::new(part.id)
                .map_err(|error| HistoryError::Corrupt(error.to_string()))?,
            provider_item_id: part
                .provider_item_id
                .map(cookie_agent_protocol::ProviderItemId::new)
                .transpose()
                .map_err(|error| HistoryError::Corrupt(error.to_string()))?,
            name: normalize_safe_code(part.name, "tool call name", warnings),
            input: part.input,
            raw_input: part.raw_input,
            metadata: part.metadata,
        },
        AssistantPart::ToolResult(part) => PersistedAssistantPart::ToolResult {
            tool_call_id: cookie_agent_protocol::ModelCallId::new(part.tool_call_id)
                .map_err(|error| HistoryError::Corrupt(error.to_string()))?,
            content: persist_tool_content(part.content, store, session)?,
            is_error: part.is_error,
            metadata: part.metadata,
        },
        AssistantPart::File(file) => PersistedAssistantPart::File {
            file: persist_file(file, store, session)?,
        },
        AssistantPart::Source(part) => PersistedAssistantPart::Source {
            id: part.id,
            url: part.url.map(|url| url.to_string()),
            title: part.title,
            media_type: part.media_type,
            excerpt: part.excerpt,
            metadata: part.metadata,
        },
        AssistantPart::ToolApproval(part) => PersistedAssistantPart::ToolApproval {
            tool_call_id: cookie_agent_protocol::ModelCallId::new(part.tool_call_id)
                .map_err(|error| HistoryError::Corrupt(error.to_string()))?,
            message: part.message,
            metadata: part.metadata,
        },
        AssistantPart::Custom(part) => PersistedAssistantPart::Custom {
            kind: normalize_safe_code(part.kind, "custom part kind", warnings),
            data: part.data,
            metadata: part.metadata,
        },
    })
}

fn restore_assistant_part(part: &PersistedAssistantPart) -> Result<AssistantPart, HistoryError> {
    Ok(match part {
        PersistedAssistantPart::Text { text, metadata } => AssistantPart::Text(TextPart {
            text: text.clone(),
            metadata: metadata.clone(),
        }),
        PersistedAssistantPart::Reasoning { text, metadata } => {
            AssistantPart::Reasoning(ReasoningPart {
                text: text.clone(),
                metadata: metadata.clone(),
            })
        }
        PersistedAssistantPart::ToolCall {
            id,
            provider_item_id,
            name,
            input,
            raw_input,
            metadata,
        } => AssistantPart::ToolCall(ToolCallPart {
            id: id.to_string(),
            provider_item_id: provider_item_id.as_ref().map(ToString::to_string),
            name: name.to_string(),
            input: input.clone(),
            raw_input: raw_input.clone(),
            metadata: metadata.clone(),
        }),
        PersistedAssistantPart::ToolResult {
            tool_call_id,
            content,
            is_error,
            metadata,
        } => AssistantPart::ToolResult(ToolResultPart {
            tool_call_id: tool_call_id.to_string(),
            content: restore_tool_content(content)?,
            is_error: *is_error,
            metadata: metadata.clone(),
        }),
        PersistedAssistantPart::File { file } => AssistantPart::File(restore_file(file)?),
        PersistedAssistantPart::Source {
            id,
            url,
            title,
            media_type,
            excerpt,
            metadata,
        } => AssistantPart::Source(SourcePart {
            id: id.clone(),
            url: url
                .as_ref()
                .map(|url| url.parse())
                .transpose()
                .map_err(|error| HistoryError::Corrupt(format!("invalid source URL: {error}")))?,
            title: title.clone(),
            media_type: media_type.clone(),
            excerpt: excerpt.clone(),
            metadata: metadata.clone(),
        }),
        PersistedAssistantPart::ToolApproval {
            tool_call_id,
            message,
            metadata,
        } => AssistantPart::ToolApproval(ToolApprovalPart {
            tool_call_id: tool_call_id.to_string(),
            message: message.clone(),
            metadata: metadata.clone(),
        }),
        PersistedAssistantPart::Custom {
            kind,
            data,
            metadata,
        } => AssistantPart::Custom(CustomPart {
            kind: kind.to_string(),
            data: data.clone(),
            metadata: metadata.clone(),
        }),
    })
}

fn persist_tool_content(
    content: ToolContent,
    store: &ArtifactRouter,
    session: SessionId,
) -> Result<PersistedToolContent, HistoryError> {
    Ok(match content {
        ToolContent::Text(text) => PersistedToolContent::Text { text },
        ToolContent::Json(value) => PersistedToolContent::Json { value },
        ToolContent::Mixed(values) => PersistedToolContent::Mixed {
            values: values
                .into_iter()
                .map(|value| match value {
                    ContentValue::Text(text) => Ok(PersistedContentValue::Text { text }),
                    ContentValue::Json(value) => Ok(PersistedContentValue::Json { value }),
                    ContentValue::File(file) => Ok(PersistedContentValue::File {
                        file: persist_file(file, store, session)?,
                    }),
                })
                .collect::<Result<_, HistoryError>>()?,
        },
        ToolContent::Denied { reason } => PersistedToolContent::Denied { reason },
        // Only a tool message's result loads tools; a provider-executed
        // result in an assistant turn never does, so its text is all of it.
        ToolContent::LoadTools { text, .. } => PersistedToolContent::Text { text },
    })
}

fn restore_tool_content(content: &PersistedToolContent) -> Result<ToolContent, HistoryError> {
    Ok(match content {
        PersistedToolContent::Text { text } => ToolContent::Text(text.clone()),
        PersistedToolContent::Json { value } => ToolContent::Json(value.clone()),
        PersistedToolContent::Mixed { values } => ToolContent::Mixed(
            values
                .iter()
                .map(|value| match value {
                    PersistedContentValue::Text { text } => Ok(ContentValue::Text(text.clone())),
                    PersistedContentValue::Json { value } => Ok(ContentValue::Json(value.clone())),
                    PersistedContentValue::File { file } => {
                        Ok(ContentValue::File(restore_file(file)?))
                    }
                })
                .collect::<Result<_, HistoryError>>()?,
        ),
        PersistedToolContent::Denied { reason } => ToolContent::Denied {
            reason: reason.clone(),
        },
    })
}

fn persist_file(
    file: FilePart,
    store: &ArtifactRouter,
    session: SessionId,
) -> Result<PersistedFilePart, HistoryError> {
    let source = match file.source {
        FileSource::Bytes(bytes) => persisted_artifact(store, session, &bytes)?,
        FileSource::Text(text) => persisted_artifact(store, session, text.as_bytes())?,
        FileSource::Url(url) => PersistedFileSource::Url {
            url: url.to_string(),
        },
        FileSource::ProviderReference { provider, id } => PersistedFileSource::ProviderReference {
            provider_id: cookie_agent_protocol::ProviderId::new(provider.as_str())
                .map_err(|error| HistoryError::Corrupt(error.to_string()))?,
            id: cookie_agent_protocol::SafeDisplayText::new(id)
                .map_err(|error| HistoryError::Corrupt(error.to_string()))?,
        },
    };
    Ok(PersistedFilePart {
        media_type: cookie_agent_protocol::MimeType::new(file.media_type)
            .map_err(|error| HistoryError::Corrupt(error.to_string()))?,
        filename: file.filename,
        source,
        metadata: file.metadata,
        folder: None,
    })
}

fn persisted_artifact(
    store: &ArtifactRouter,
    session: SessionId,
    bytes: &[u8],
) -> Result<PersistedFileSource, HistoryError> {
    let (reference, sha256) = store.retain(session, bytes)?;
    Ok(PersistedFileSource::Artifact {
        byte_length: bytes.len() as u64,
        sha256: Sha256Digest::new(sha256)
            .map_err(|error| HistoryError::Corrupt(error.to_string()))?,
        reference,
    })
}

fn restore_file(file: &PersistedFilePart) -> Result<FilePart, HistoryError> {
    let source = match &file.source {
        PersistedFileSource::Artifact { .. } => {
            return Err(HistoryError::Corrupt(
                "persisted artifact file was restored without the artifact store".into(),
            ));
        }
        PersistedFileSource::Url { url } => FileSource::Url(
            url.parse()
                .map_err(|error| HistoryError::Corrupt(format!("invalid file URL: {error}")))?,
        ),
        PersistedFileSource::ProviderReference { provider_id, id } => {
            FileSource::ProviderReference {
                provider: ProviderId::new(provider_id.as_str()),
                id: id.to_string(),
            }
        }
    };
    Ok(FilePart {
        media_type: file.media_type.to_string(),
        filename: file.filename.clone(),
        source,
        metadata: file.metadata.clone(),
    })
}

fn restore_file_with_store(
    file: &PersistedFilePart,
    store: SessionArtifacts<'_>,
) -> Result<Result<FilePart, String>, HistoryError> {
    if let PersistedFileSource::Artifact {
        byte_length,
        sha256,
        reference,
    } = &file.source
    {
        let attachment = ToolAttachment {
            mime_type: file.media_type.clone(),
            filename: file.filename.clone(),
            byte_length: *byte_length,
            sha256: sha256.clone(),
            reference: reference.clone(),
        };
        return attachment_file(&attachment, store);
    }
    restore_file(file).map(Ok)
}

fn persist_replay(
    artifact: OvenReplayArtifact,
    binding: &FrozenModelBinding,
) -> Result<NativeReplayArtifact, HistoryError> {
    let wire_model = binding
        .descriptor
        .provider_metadata
        .get("cookie_agent.wire_model_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(binding.descriptor.identity.model_id.as_str());
    let wire_provider = binding
        .descriptor
        .provider_metadata
        .get("cookie_agent.wire_provider_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or(binding.descriptor.identity.provider_id.as_str());
    if artifact.adapter_id() != &binding.descriptor.adapter_id
        || artifact.scope().provider_id.as_str() != wire_provider
        || artifact.scope().model_id.as_str() != wire_model
        || artifact
            .source_wire_model_id()
            .is_some_and(|source| source.as_str() != wire_model)
    {
        return Err(HistoryError::Corrupt(
            "native replay artifact does not match its exact frozen model binding".into(),
        ));
    }
    let scope = NativeContextScope {
        provider_id: binding.selection.model.provider_id(),
        model_id: binding.selection.model.model_id(),
        resource_id: cookie_agent_protocol::SafeDisplayText::new(
            artifact.scope().resource_id.as_str(),
        )
        .map_err(|error| HistoryError::Corrupt(error.to_string()))?,
    };
    NativeReplayArtifact::new(
        cookie_agent_protocol::SafeCode::new(artifact.adapter_id().as_str())
            .map_err(|error| HistoryError::Corrupt(error.to_string()))?,
        cookie_agent_protocol::Sha256Digest::new(binding.selection_fingerprint.as_str())
            .map_err(|error| HistoryError::Corrupt(error.to_string()))?,
        scope,
        artifact.payload().clone(),
    )
    .map_err(|error| HistoryError::Corrupt(error.to_string()))
}

fn restore_replay(
    artifact: &NativeReplayArtifact,
    resolved_model: &ResolvedModelRef,
    _binding: &FrozenModelBinding,
    source_wire_model_id: Option<&str>,
) -> (Option<OvenReplayArtifact>, Option<ReplayDisposition>) {
    // Persisted-turn integrity: the artifact must have been recorded by the
    // adapter the turn itself resolved to, before any current-eligibility
    // checks expose its opaque payload. Artifacts record the Oven adapter ID
    // while the persisted turn carries the protocol adapter ID, so compare
    // through the shared family mapping.
    if cookie_agent_models::adapters::wire_adapter_for_protocol(artifact.adapter_id().as_str())
        .is_none()
        || crate::policy::wire_adapter(artifact.adapter_id().as_str()) != resolved_model.adapter_id
    {
        return (
            None,
            Some(ReplayDisposition::DiscardedInvalidPayload {
                reason: safe_replay_reason(
                    "native replay adapter does not match its persisted model turn",
                ),
            }),
        );
    }
    if artifact.selection_fingerprint() != &resolved_model.selection_fingerprint
        || artifact.scope().provider_id != resolved_model.provider_id
        || artifact.scope().model_id != resolved_model.model_id
    {
        return (
            None,
            Some(ReplayDisposition::DiscardedInvalidPayload {
                reason: safe_replay_reason(
                    "native replay identity does not match its persisted model turn",
                ),
            }),
        );
    }
    // Source attribution is integrity data. Target codecs decide block eligibility.
    let scope = match restore_scope(artifact.scope()) {
        Ok(scope) => scope,
        Err(error) => {
            return (
                None,
                Some(ReplayDisposition::DiscardedInvalidPayload {
                    reason: safe_replay_reason(&error.to_string()),
                }),
            );
        }
    };
    match OvenReplayArtifact::new(
        AdapterId::new(artifact.adapter_id().as_str()),
        scope,
        artifact.payload().clone(),
    )
    .and_then(|artifact| match source_wire_model_id {
        Some(source) => artifact.with_source_wire_model_id(oven_sdk::ModelId::new(source)),
        None => Ok(artifact),
    }) {
        Ok(artifact) => (Some(artifact), None),
        Err(error) => (
            None,
            Some(ReplayDisposition::DiscardedInvalidPayload {
                reason: safe_replay_reason(&error.to_string()),
            }),
        ),
    }
}

fn exact_adapter_code(value: &str) -> SafeCode {
    SafeCode::new(value).unwrap_or_else(|_| {
        SafeCode::new("invalid-adapter-id").expect("static adapter fallback is valid")
    })
}

fn safe_replay_reason(value: &str) -> SafeErrorMessage {
    SafeErrorMessage::new(sanitize_control_free(value, SafeErrorMessage::MAX_BYTES))
        .expect("sanitized replay reason")
}

fn restore_scope(scope: &NativeContextScope) -> Result<OvenNativeContextScope, HistoryError> {
    OvenNativeContextScope::new(
        ProviderId::new(scope.provider_id.as_str()),
        oven_sdk::ModelId::new(scope.model_id.as_str()),
        ResourceId::new(scope.resource_id.as_str())?,
    )
    .map_err(HistoryError::from)
}

pub(crate) fn persist_native_context(
    window: OvenNativeContextWindow,
    binding: &FrozenModelBinding,
) -> Result<cookie_agent_protocol::NativeContextWindow, HistoryError> {
    cookie_agent_protocol::NativeContextWindow::new(
        exact_adapter_code(window.adapter_id().as_str()),
        binding.blueprint_fingerprint.clone(),
        NativeContextScope {
            provider_id: binding.selection.model.provider_id(),
            model_id: binding.selection.model.model_id(),
            resource_id: cookie_agent_protocol::SafeDisplayText::new(
                window.scope().resource_id.as_str(),
            )
            .map_err(|error| HistoryError::Corrupt(error.to_string()))?,
        },
        window.payload().clone(),
    )
    .map_err(|error| HistoryError::Corrupt(error.to_string()))
}

fn restore_native_context(
    window: &cookie_agent_protocol::NativeContextWindow,
    binding: &FrozenModelBinding,
) -> Result<OvenNativeContextWindow, HistoryError> {
    let identity = |key: &str, fallback: &str| -> Result<String, HistoryError> {
        match binding.descriptor.provider_metadata.get(key) {
            None => Ok(fallback.into()),
            Some(serde_json::Value::String(value)) => Ok(value.clone()),
            Some(_) => Err(HistoryError::Corrupt(
                "invalid frozen wire identity metadata".into(),
            )),
        }
    };
    let scope = OvenNativeContextScope::new(
        ProviderId::new(identity(
            "cookie_agent.wire_provider_id",
            binding.descriptor.identity.provider_id.as_str(),
        )?),
        oven_sdk::ModelId::new(identity(
            "cookie_agent.wire_model_id",
            binding.descriptor.identity.model_id.as_str(),
        )?),
        ResourceId::new(window.scope().resource_id.as_str())?,
    )?;
    OvenNativeContextWindow::new(
        AdapterId::new(window.adapter_id().as_str()),
        scope,
        window.payload().clone(),
    )
    .map_err(|error| HistoryError::Corrupt(error.to_string()))
}

/// Converts adapter usage for persistence. Some gateways report a hard zero
/// reasoning count even when the turn streamed reasoning text; that count is
/// recorded as unknown, along with the text/reasoning split derived from it.
pub(crate) fn persist_usage(mut usage: oven_sdk::Usage, content: &[AssistantPart]) -> Usage {
    if usage.output_tokens_reasoning == Some(0)
        && content.iter().any(
            |part| matches!(part, AssistantPart::Reasoning(part) if !part.text.trim().is_empty()),
        )
    {
        usage.output_tokens_reasoning = None;
        usage.output_tokens_text = None;
    }
    Usage {
        input_tokens: usage.input_tokens,
        input_tokens_no_cache: usage.input_tokens_no_cache,
        input_tokens_cache_read: usage.input_tokens_cache_read,
        input_tokens_cache_write: usage.input_tokens_cache_write,
        output_tokens: usage.output_tokens,
        output_tokens_text: usage.output_tokens_text,
        output_tokens_reasoning: usage.output_tokens_reasoning,
    }
}

fn restore_usage(usage: &Usage) -> oven_sdk::Usage {
    oven_sdk::Usage {
        input_tokens: usage.input_tokens,
        input_tokens_no_cache: usage.input_tokens_no_cache,
        input_tokens_cache_read: usage.input_tokens_cache_read,
        input_tokens_cache_write: usage.input_tokens_cache_write,
        input_tokens_cache_write_by_ttl: Default::default(),
        output_tokens: usage.output_tokens,
        output_tokens_text: usage.output_tokens_text,
        output_tokens_reasoning: usage.output_tokens_reasoning,
        raw: None,
    }
}

fn persist_finish_reason(reason: FinishReason) -> ModelFinishReason {
    match reason {
        FinishReason::Stop => ModelFinishReason::Stop,
        FinishReason::ToolCalls => ModelFinishReason::ToolCalls,
        FinishReason::Length => ModelFinishReason::Length,
        FinishReason::ContentFilter => ModelFinishReason::ContentFilter,
        FinishReason::Cancelled => ModelFinishReason::Cancelled,
        FinishReason::Error => ModelFinishReason::Error,
        FinishReason::Aborted => ModelFinishReason::Aborted,
        FinishReason::Timeout => ModelFinishReason::Timeout,
        FinishReason::Refused => ModelFinishReason::Refused,
        FinishReason::Unknown => ModelFinishReason::Unknown,
        FinishReason::Other(value) => ModelFinishReason::Other(value),
    }
}

fn restore_finish_reason(reason: &ModelFinishReason) -> FinishReason {
    match reason {
        ModelFinishReason::Stop => FinishReason::Stop,
        ModelFinishReason::ToolCalls => FinishReason::ToolCalls,
        ModelFinishReason::Length => FinishReason::Length,
        ModelFinishReason::ContentFilter => FinishReason::ContentFilter,
        ModelFinishReason::Cancelled => FinishReason::Cancelled,
        ModelFinishReason::Error => FinishReason::Error,
        ModelFinishReason::Aborted => FinishReason::Aborted,
        ModelFinishReason::Timeout => FinishReason::Timeout,
        ModelFinishReason::Refused => FinishReason::Refused,
        ModelFinishReason::Unknown => FinishReason::Unknown,
        ModelFinishReason::Other(value) => FinishReason::Other(value.clone()),
    }
}

// Artifact-backed files need the store only while assembling a live request.
fn restore_assistant_part_with_store(
    part: &PersistedAssistantPart,
    store: SessionArtifacts<'_>,
) -> Result<AssistantPart, HistoryError> {
    match part {
        PersistedAssistantPart::File { file } => Ok(match restore_file_with_store(file, store)? {
            Ok(file) => AssistantPart::File(file),
            Err(note) => AssistantPart::Text(TextPart::new(note)),
        }),
        PersistedAssistantPart::ToolResult {
            tool_call_id,
            content: PersistedToolContent::Mixed { values },
            is_error,
            metadata,
        } => {
            let values = values
                .iter()
                .map(|value| match value {
                    PersistedContentValue::Text { text } => Ok(ContentValue::Text(text.clone())),
                    PersistedContentValue::Json { value } => Ok(ContentValue::Json(value.clone())),
                    PersistedContentValue::File { file } => {
                        Ok(match restore_file_with_store(file, store)? {
                            Ok(file) => ContentValue::File(file),
                            Err(note) => ContentValue::Text(note),
                        })
                    }
                })
                .collect::<Result<_, HistoryError>>()?;
            Ok(AssistantPart::ToolResult(ToolResultPart {
                tool_call_id: tool_call_id.to_string(),
                content: ToolContent::Mixed(values),
                is_error: *is_error,
                metadata: metadata.clone(),
            }))
        }
        _ => restore_assistant_part(part),
    }
}

fn restore_turn_with_store(
    turn: &PersistedModelTurn,
    resolved_model: &ResolvedModelRef,
    store: SessionArtifacts<'_>,
    binding: &FrozenModelBinding,
) -> Result<(CompletedTurn, Option<ReplayDisposition>), HistoryError> {
    let (native_replay, replay_disposition) =
        turn.native_replay
            .as_ref()
            .map_or((None, None), |artifact| {
                restore_replay(
                    artifact,
                    resolved_model,
                    binding,
                    turn.provider_metadata
                        .get(responses_switch::SOURCE_WIRE_MODEL)
                        .and_then(serde_json::Value::as_str),
                )
            });
    // A model switch may project normalized reasoning only when the target
    // declares support for replaying provider-authoritative reasoning.
    let preserve_reasoning =
        native_replay.is_some() || binding.descriptor.capabilities.replay.reasoning;
    Ok((
        CompletedTurn {
            message: AssistantMessage {
                content: turn
                    .content
                    .iter()
                    .filter(|part| {
                        preserve_reasoning
                            || !matches!(part, PersistedAssistantPart::Reasoning { .. })
                    })
                    .map(|part| restore_assistant_part_with_store(part, store))
                    .collect::<Result<_, _>>()?,
                provider_options: turn.provider_options.clone(),
            },
            finish: Finish {
                usage: restore_usage(&turn.usage),
                finish_reason: restore_finish_reason(&turn.finish_reason),
                response_metadata: turn.response_metadata.clone(),
                provider_metadata: turn.provider_metadata.clone(),
                native_replay,
                reasoning_transformations: Vec::new(),
            },
            warnings: Vec::new(),
        },
        replay_disposition,
    ))
}

fn scope_selection(scope: &OvenNativeContextScope) -> ModelSelection {
    let provider = cookie_agent_protocol::ProviderId::new(scope.provider_id.as_str())
        .expect("validated provider id");
    let model = cookie_agent_protocol::ProviderModelId::new(scope.model_id.as_str())
        .expect("validated model id");
    ModelSelection {
        model: cookie_agent_protocol::ModelKey::new(provider, model).expect("validated model key"),
        variant: None,
    }
}

fn sanitize_control_free(value: &str, maximum: usize) -> String {
    let mut output = String::with_capacity(value.len().min(maximum));
    for character in value.chars() {
        if output.len() >= maximum {
            break;
        }
        let replacement = if character.is_control() {
            ' '
        } else {
            character
        };
        if output.len() + replacement.len_utf8() > maximum {
            break;
        }
        output.push(replacement);
    }
    if output.is_empty() {
        "unavailable".to_owned()
    } else {
        output
    }
}

/// Normalize a model-supplied identifier into a valid [`SafeCode`].
///
/// Providers can emit tool-call names and custom part kinds that are not valid
/// `SafeCode` values. Stored history cannot represent those, so coerce them to a
/// valid placeholder and record a user-visible warning instead of failing the run.
fn normalize_safe_code(
    value: String,
    label: &str,
    warnings: &mut Vec<SafeErrorMessage>,
) -> SafeCode {
    if is_valid_safe_code(&value) {
        return SafeCode::new(value).expect("validated model identifier");
    }
    let normalized = normalized_code(&value);
    let original = sanitize_control_free(&value, SafeErrorMessage::MAX_BYTES);
    warnings.push(
        SafeErrorMessage::new(sanitize_control_free(
            &format!(
                "model {label} \"{original}\" was normalized to \"{normalized}\" because it is not a valid identifier"
            ),
            SafeErrorMessage::MAX_BYTES,
        ))
        .expect("sanitized normalization warning is valid"),
    );
    SafeCode::new(normalized).expect("normalized model identifier is valid")
}

/// Mirrors [`SafeCode::new`] without consuming the caller's string, so valid
/// identifiers move into the [`SafeCode`] without an extra allocation.
fn is_valid_safe_code(value: &str) -> bool {
    (1..=SafeCode::MAX_BYTES).contains(&value.len())
        && value.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || (index > 0 && matches!(byte, b'.' | b'_' | b'-'))
        })
}

/// Deduplicate and bound warnings so the persisted [`PersistedModelTurn`] event
/// satisfies `ModelTurnCommitted`'s 256-warning limit. Identical warnings
/// collapse first; if the remainder still exceeds the cap, keep the earliest
/// warnings and append one deterministic truncation summary.
fn coalesce_warnings(warnings: Vec<SafeErrorMessage>) -> Vec<SafeErrorMessage> {
    const MAX_WARNINGS: usize = 256;
    let mut seen = HashSet::new();
    let mut deduped = Vec::with_capacity(warnings.len());
    for warning in warnings {
        if seen.insert(warning.clone()) {
            deduped.push(warning);
        }
    }
    if deduped.len() <= MAX_WARNINGS {
        return deduped;
    }
    let omitted = deduped.len() - (MAX_WARNINGS - 1);
    deduped.truncate(MAX_WARNINGS - 1);
    deduped.push(
        SafeErrorMessage::new(format!("additional warnings truncated ({omitted} omitted)"))
            .expect("bounded truncation summary is valid"),
    );
    deduped
}

fn normalized_code(value: &str) -> String {
    let mut code = value
        .bytes()
        .take(SafeCode::MAX_BYTES)
        .map(|byte| {
            if byte.is_ascii_alphanumeric() {
                char::from(byte.to_ascii_lowercase())
            } else {
                '_'
            }
        })
        .collect::<String>();
    if code.is_empty() {
        code.push_str("unnamed-tool");
    }
    if !code.as_bytes()[0].is_ascii_lowercase() && !code.as_bytes()[0].is_ascii_digit() {
        code.insert(0, 'x');
    }
    code.truncate(SafeCode::MAX_BYTES);
    code
}

#[cfg(test)]
mod tests;
