//! A native replay marker read from an ACP agent's recorded compaction.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use cookie_agent_protocol::{
    ACP_MODEL_PROVIDER, AcpCompactionState, AcpSessionRecord, AcpSessionStart, EventPayload, RunId,
    StoredEvent,
};

/// A view of the ACP runs replaced by the summary. Keep the run that
/// received the update whole, so an update in the middle of a tool exchange
/// does not split the exchange or discard the input that started the run.
#[derive(Clone)]
pub(super) struct ReplayMarker<'a> {
    pub(super) summary: &'a str,
    pub(super) before_seq: u64,
    pub(super) seeded_by: Option<u64>,
    runs: Arc<HashSet<RunId>>,
}

impl ReplayMarker<'_> {
    pub(super) fn replaces(&self, event: &StoredEvent) -> bool {
        event.seq < self.before_seq && event.run_id.is_some_and(|run| self.runs.contains(&run))
    }
}

/// Reuse the compaction of the last ACP conversation with recorded activity,
/// even after native turns have followed it. The update's run identifies the
/// agent, and `acp_session_started` distinguishes a new conversation from a
/// resume or a fork of that same conversation. Option changes can start a
/// session without a turn; don't take that to mean it took over the history.
/// A Cookie checkpoint supersedes ACP compactions before it.
pub(super) fn replay_marker<'a>(events: &[&'a StoredEvent]) -> Option<ReplayMarker<'a>> {
    replay(events).marker
}

#[derive(Clone, Default)]
pub(super) struct Replay<'a> {
    pub(super) marker: Option<ReplayMarker<'a>>,
    pub(super) completed: bool,
}

pub(super) fn replay<'a>(events: &[&'a StoredEvent]) -> Replay<'a> {
    let since = events
        .iter()
        .rposition(|event| {
            matches!(
                event.payload,
                EventPayload::ContextCheckpointCommitted { .. }
            )
        })
        .map_or(events, |index| &events[index + 1..]);
    if !since.iter().any(|event| completed(event).is_some()) {
        return Replay::default();
    }

    #[derive(Default)]
    struct Conversation<'a> {
        record: Option<&'a AcpSessionRecord>,
        runs: HashSet<RunId>,
        replay: Replay<'a>,
    }
    let mut agents = HashMap::<_, Conversation<'a>>::new();
    let mut runs = HashMap::new();
    let mut latest = Replay::default();

    // Include a RunStarted before the checkpoint: an ACP handoff commits
    // the Cookie summary within the run that starts the new conversation.
    for &event in events {
        if let (Some(run), EventPayload::RunStarted { selection, .. }) =
            (event.run_id, &event.payload)
            && selection.model.model.provider_id().as_str() == ACP_MODEL_PROVIDER
        {
            runs.insert(run, (&selection.agent, event.seq));
        }
    }
    for &event in since {
        match &event.payload {
            EventPayload::AcpSessionStarted { record } => {
                let conversation = agents.entry(&record.agent).or_default();
                if !conversation.record.is_some_and(|prior| {
                    prior.runtime_id == record.runtime_id
                        && prior.runtime_agent == record.runtime_agent
                        && match record.how {
                            AcpSessionStart::Resumed | AcpSessionStart::Loaded => {
                                record.acp_session_id == prior.acp_session_id
                            }
                            AcpSessionStart::Forked => {
                                record.forked_from.as_deref() == Some(prior.acp_session_id.as_str())
                            }
                            _ => false,
                        }
                }) {
                    *conversation = Conversation::default();
                }
                conversation.record = Some(record);
            }
            EventPayload::ModelTurnCommitted { resolved_model, .. }
                if resolved_model.selection.model.provider_id().as_str() == ACP_MODEL_PROVIDER =>
            {
                latest = Replay::default();
                if let Some(run) = event.run_id
                    && let Some((agent, _)) = runs.get(&run)
                    && let Some(conversation) = agents.get_mut(agent)
                {
                    conversation.runs.insert(run);
                    latest.clone_from(&conversation.replay);
                }
            }
            EventPayload::AcpSessionUpdated { .. } => {
                if let Some(summary) = completed(event)
                    && let Some(run) = event.run_id
                    && let Some((agent, before_seq)) = runs.get(&run)
                {
                    let conversation = agents.entry(agent).or_default();
                    conversation.replay.completed = true;
                    if let Some(summary) = summary
                        && let Some(record) = conversation.record
                    {
                        conversation.replay.marker = Some(ReplayMarker {
                            summary,
                            before_seq: *before_seq,
                            seeded_by: record.seeded_by_checkpoint,
                            runs: Arc::new(conversation.runs.clone()),
                        });
                    }
                    conversation.runs.insert(run);
                    latest.clone_from(&conversation.replay);
                }
            }
            _ => {}
        }
    }
    latest
}

/// A completed update, which may have no usable summary.
pub(super) fn completed(event: &StoredEvent) -> Option<Option<&str>> {
    let EventPayload::AcpSessionUpdated { update } = &event.payload else {
        return None;
    };
    let compaction = update.compaction.as_ref()?;
    (compaction.state == AcpCompactionState::Completed).then(|| {
        compaction
            .summary
            .as_deref()
            .filter(|text| !text.trim().is_empty())
    })
}
