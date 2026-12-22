//! A compaction's row: where it stands, what settles around it, and when
//! it stops being in progress.

use cookie_agent_protocol::{
    AttemptId, ContextCheckpoint, ContextCheckpointBoundaries, ContextCheckpointBudgets,
    ContextCheckpointCommit, InternalAgentBackend, InternalAgentInvocationId, InternalAgentKind,
    InternalAgentOutcome, InternalAgentRunId, InternalSummaryCheckpoint, Open, SafeCode,
    SafeDisplayText, SafeInternalAgentCall, SafeInternalAgentResult, Sha256Digest,
    SummaryByteLimit,
};

use super::*;

fn at(seq: u64) -> jiff::Timestamp {
    jiff::Timestamp::new(seq as i64, 0).expect("timestamp")
}

fn model() -> ResolvedModelRef {
    serde_json::from_value(serde_json::json!({
        "provider_id": "test",
        "model_id": "test",
        "adapter_id": "openai-compatible",
        "selection": {"model": "test/test", "variant": null},
        "selection_fingerprint": "a".repeat(64)
    }))
    .expect("resolved model")
}

/// A session whose events of run `run` (none outside a run) reduce at the
/// time of their sequence.
struct Session {
    id: SessionId,
    state: SessionState,
}

impl Session {
    fn new() -> Self {
        Self {
            id: SessionId::new_v7(),
            state: SessionState::default(),
        }
    }

    fn apply(&mut self, run: Option<RunId>, seq: u64, payload: EventPayload) {
        reduce_event(&mut self.state, self.id, run, seq, at(seq), payload);
        self.state.version = self.state.version.wrapping_add(1);
    }

    fn live(&mut self, seq: u64, payload: EventPayload) {
        reduce_transient(&mut self.state, at(seq), payload);
        self.state.version = self.state.version.wrapping_add(1);
    }

    /// Work of `run` at `seq`: an attempt that thinks. Returns its block.
    fn work(&mut self, run: RunId, seq: u64) -> u64 {
        self.apply(
            Some(run),
            seq,
            EventPayload::ModelAttemptStarted {
                attempt_id: AttemptId::new_v7(),
                attempt_ordinal: 1,
                fallback_index: 0,
                retry_ordinal: 0,
                resolved_model: model(),
                prompt_fingerprint: Sha256Digest::of_bytes(b"prompt"),
            },
        );
        let block = self
            .state
            .transcript
            .iter()
            .rev()
            .find_map(|item| match item {
                TranscriptItem::Assistant { id, .. } => Some(*id),
                _ => None,
            })
            .expect("a block");
        append_assistant_delta(
            &mut self.state,
            block,
            seq,
            "**Reading the notes**".into(),
            AssistantPartKind::Thinking,
            at(seq),
        );
        // As a client's store does after each change.
        self.state.version = self.state.version.wrapping_add(1);
        block
    }

    /// The work row of the fold `block` starts, at time 100.
    #[track_caller]
    fn fold(&self, block: u64) -> transcript_mode::WorkSummary {
        let plan = self.state.fold_plan();
        let Some(transcript_mode::ItemFold::Block(fold)) = plan.get(block) else {
            panic!("block {block} is not folded");
        };
        let key = fold
            .children
            .iter()
            .find_map(|child| match child {
                transcript_mode::ChildFold::Work { key, starts: true } => Some(*key),
                _ => None,
            })
            .expect("a fold");
        plan.work_row(&self.state, key, at(100), 0)
            .expect("a work row")
            .summary
    }

    /// The rows, by kind; diagnostics left out.
    fn rows(&self) -> Vec<&'static str> {
        self.state
            .transcript
            .iter()
            .filter_map(|item| match item {
                TranscriptItem::Assistant { .. } => Some("work"),
                TranscriptItem::Compacting { source, .. } => Some(match source {
                    CompactingSource::Summary { .. } => "compacting (summary)",
                    CompactingSource::Native { .. } => "compacting (native)",
                    CompactingSource::Agent { .. } => "compacting (agent)",
                }),
                TranscriptItem::Compaction { .. } | TranscriptItem::AgentCompaction { .. } => {
                    Some("compacted")
                }
                TranscriptItem::Event { .. } => None,
                _ => Some("other"),
            })
            .collect()
    }

    /// The ID of the row at `index` of [`Self::rows`]' kinds.
    fn id_of(&self, kind: fn(&TranscriptItem) -> bool) -> u64 {
        self.state
            .transcript
            .iter()
            .find(|item| kind(item))
            .map(TranscriptItem::id)
            .expect("the row")
    }
}

fn compacting(item: &TranscriptItem) -> bool {
    matches!(item, TranscriptItem::Compacting { .. })
}

fn compacted(item: &TranscriptItem) -> bool {
    matches!(
        item,
        TranscriptItem::Compaction { .. } | TranscriptItem::AgentCompaction { .. }
    )
}

fn summary_started(invocation: InternalAgentInvocationId) -> EventPayload {
    EventPayload::InternalAgentStarted {
        invocation_id: invocation,
        internal_run_id: InternalAgentRunId::new_v7(),
        kind: InternalAgentKind::ContextCompaction,
        backend: InternalAgentBackend::Model {
            resolved_model: model(),
        },
        call: SafeInternalAgentCall {
            name: SafeCode::new("context_compaction").unwrap(),
            input_summary: SafeDisplayText::new("bounded input").unwrap(),
            input_digest: Sha256Digest::of_bytes(b"input"),
        },
    }
}

fn summary_finished(
    invocation: InternalAgentInvocationId,
    outcome: InternalAgentOutcome,
) -> EventPayload {
    EventPayload::InternalAgentFinished {
        invocation_id: invocation,
        internal_run_id: InternalAgentRunId::new_v7(),
        kind: InternalAgentKind::ContextCompaction,
        outcome: Open::Known(outcome),
    }
}

fn landed() -> InternalAgentOutcome {
    InternalAgentOutcome::Completed {
        result: SafeInternalAgentResult {
            output_summary: SafeDisplayText::new("summary").unwrap(),
            output_digest: Sha256Digest::of_bytes(b"summary"),
        },
    }
}

fn checkpoint() -> EventPayload {
    EventPayload::ContextCheckpointCommitted {
        commit: ContextCheckpointCommit {
            reason: None,
            context_fresh: true,
            memory_in_summary: false,
            checkpoint: ContextCheckpoint::InternalSummary {
                checkpoint: InternalSummaryCheckpoint::new(
                    "summary".into(),
                    InternalAgentInvocationId::new_v7(),
                    InternalAgentRunId::new_v7(),
                    SummaryByteLimit::new(1024).unwrap(),
                )
                .unwrap(),
                native: None,
                folded_tools: Vec::new(),
            },
            boundaries: ContextCheckpointBoundaries {
                source_from_seq: 1,
                source_through_seq: 2,
                recent_from_seq: None,
                input_through_seq: 2,
                prior_checkpoint_seq: None,
            },
            budgets: ContextCheckpointBudgets {
                context_limit_tokens: 100,
                trigger_tokens: 70,
                input_tokens_before: 60,
                input_tokens_after: 20,
                keep_recent_tokens: 10,
                max_summary_bytes: SummaryByteLimit::new(1024).unwrap(),
            },
        },
    }
}

fn native_started() -> EventPayload {
    EventPayload::NativeCompactionStarted {
        resolved_model: model(),
    }
}

fn native_finished() -> EventPayload {
    EventPayload::NativeCompactionFinished {
        resolved_model: model(),
    }
}

/// A run's start, as a recorded session has one.
pub(crate) fn run_started() -> EventPayload {
    const CODING: &str = include_str!(
        "../../engine/tests/fixtures/history/1/coding/01a152fa-2785-7822-b056-5a3ad818855f/events.jsonl"
    );
    CODING
        .lines()
        .map(|line| serde_json::from_str::<StoredEvent>(line).unwrap().payload)
        .find(|payload| matches!(payload, EventPayload::RunStarted { .. }))
        .expect("a run start")
}

fn run_finished() -> EventPayload {
    EventPayload::RunFinished {
        outcome: Open::Known(cookie_agent_protocol::RunOutcome::Completed {
            final_text: None,
            silent: false,
        }),
    }
}

#[test]
fn a_summary_in_a_run_settles_the_fold_above_and_the_run_goes_on_below_its_row() {
    let mut session = Session::new();
    let run = RunId::new_v7();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    let before = session.work(run, 2);
    assert!(session.fold(before).live);

    session.apply(Some(run), 5, summary_started(invocation));
    assert_eq!(session.rows(), ["work", "compacting (summary)"]);
    assert!(session.state.is_compacting());
    // The work above stops at the compaction's start, whatever the time.
    let settled = session.fold(before);
    assert!(!settled.live);
    assert_eq!(settled.elapsed, Duration::from_secs(3));
    let row = session.id_of(compacting);
    assert_eq!(
        session.state.compacting_for(row, at(17)),
        Duration::from_secs(12)
    );

    // The summary landed: its row waits for the checkpoint, which takes
    // its place.
    session.apply(Some(run), 6, summary_finished(invocation, landed()));
    assert_eq!(session.rows(), ["work", "compacting (summary)"]);
    session.apply(Some(run), 7, checkpoint());
    assert_eq!(session.rows(), ["work", "compacted"]);
    assert_eq!(session.id_of(compacted), row);
    assert!(!session.state.is_compacting());
    assert_eq!(session.fold(before).elapsed, Duration::from_secs(3));

    // The run goes on in a fold of its own, below the row.
    let after = session.work(run, 8);
    assert_ne!(after, before);
    assert_eq!(session.rows(), ["work", "compacted", "work"]);
    assert!(session.fold(after).live);
    assert!(!session.fold(before).live);
}

#[test]
fn a_native_call_and_the_summary_beside_it_show_as_one_row_in_one_place() {
    let mut session = Session::new();
    let run = RunId::new_v7();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    let before = session.work(run, 2);

    session.live(4, native_started());
    assert_eq!(session.rows(), ["work", "compacting (native)"]);
    assert!(!session.fold(before).live);
    let row = session.id_of(compacting);
    session.apply(Some(run), 5, summary_started(invocation));
    assert_eq!(session.rows(), ["work", "compacting (summary)"]);
    assert_eq!(session.id_of(compacting), row);
    // Its time runs from the first start.
    assert_eq!(
        session.state.compacting_for(row, at(10)),
        Duration::from_secs(6)
    );
    session.live(6, native_finished());
    assert_eq!(session.rows(), ["work", "compacting (summary)"]);
    session.apply(Some(run), 7, summary_finished(invocation, landed()));
    session.apply(Some(run), 8, checkpoint());
    assert_eq!(session.rows(), ["work", "compacted"]);
    assert_eq!(session.id_of(compacted), row);

    // The other way round: a native call after the summary started adds
    // no row.
    let mut session = Session::new();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    session.work(run, 2);
    session.apply(Some(run), 3, summary_started(invocation));
    session.live(4, native_started());
    assert_eq!(session.rows(), ["work", "compacting (summary)"]);
    session.live(5, native_finished());
    assert_eq!(session.rows(), ["work", "compacting (summary)"]);
}

#[test]
fn a_compaction_outside_a_run_shows_alone_and_leaves_the_last_fold_as_it_was() {
    let mut session = Session::new();
    let run = RunId::new_v7();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    let before = session.work(run, 2);
    session.apply(Some(run), 4, run_finished());
    let finished = session.fold(before);
    assert!(!finished.live);

    // A manual compaction records its events under the session's last run.
    session.apply(Some(run), 10, summary_started(invocation));
    assert_eq!(session.rows(), ["work", "compacting (summary)"]);
    assert_eq!(session.fold(before), finished);
    session.apply(Some(run), 11, summary_finished(invocation, landed()));
    assert!(!session.state.is_compacting());
    session.apply(Some(run), 12, checkpoint());
    assert_eq!(session.rows(), ["work", "compacted"]);
    assert_eq!(session.fold(before), finished);
}

#[test]
fn an_agents_compaction_settles_the_fold_above_and_completes_in_its_place() {
    use cookie_agent_protocol::{AcpCompaction, AcpCompactionState, AcpSessionUpdate};
    let compaction = |state| EventPayload::AcpSessionUpdated {
        update: AcpSessionUpdate {
            compaction: Some(AcpCompaction {
                compaction_id: "c1".into(),
                state,
                summary: (state == AcpCompactionState::Completed).then(|| "notes".into()),
            }),
            ..AcpSessionUpdate::default()
        },
    };
    let mut session = Session::new();
    let run = RunId::new_v7();
    session.apply(Some(run), 1, run_started());
    let before = session.work(run, 2);
    session.apply(Some(run), 4, compaction(AcpCompactionState::InProgress));
    assert_eq!(session.rows(), ["work", "compacting (agent)"]);
    assert!(!session.fold(before).live);
    let row = session.id_of(compacting);
    session.apply(Some(run), 9, compaction(AcpCompactionState::Completed));
    assert_eq!(session.rows(), ["work", "compacted"]);
    assert_eq!(session.id_of(compacted), row);
    session.work(run, 10);
    assert_eq!(session.rows(), ["work", "compacted", "work"]);

    // A failed one leaves no row, and the run goes on as one fold.
    let mut session = Session::new();
    session.apply(Some(run), 1, run_started());
    let before = session.work(run, 2);
    session.apply(Some(run), 4, compaction(AcpCompactionState::InProgress));
    session.apply(Some(run), 5, compaction(AcpCompactionState::Failed));
    assert_eq!(session.rows(), ["work"]);
    assert!(!session.state.is_compacting());
    session.work(run, 6);
    assert_eq!(session.rows(), ["work", "work"]);
    assert!(session.fold(before).live);
}

#[test]
fn a_compaction_stops_being_in_progress_once_nothing_runs_it() {
    let run = RunId::new_v7();

    // A summary that failed or a restart cut off ends with its own event.
    for outcome in [
        InternalAgentOutcome::Interrupted { reason: None },
        InternalAgentOutcome::Cancelled { reason: None },
    ] {
        let mut session = Session::new();
        let invocation = InternalAgentInvocationId::new_v7();
        session.apply(Some(run), 1, summary_started(invocation));
        session.apply(Some(run), 2, summary_finished(invocation, outcome));
        assert!(session.rows().is_empty());
        assert!(!session.state.is_compacting());
    }

    // A native call its run's end cut off.
    let mut session = Session::new();
    session.apply(Some(run), 1, run_started());
    session.work(run, 2);
    session.live(3, native_started());
    session.apply(Some(run), 4, run_finished());
    assert_eq!(session.rows(), ["work"]);
    assert!(!session.state.is_compacting());

    // A native call outside a run, left by a restart, ends as a run starts.
    let mut session = Session::new();
    session.live(1, native_started());
    assert!(session.state.is_compacting());
    session.apply(Some(RunId::new_v7()), 2, run_started());
    assert!(session.rows().is_empty());
    assert!(!session.state.is_compacting());

    // A landed summary whose checkpoint never came ends as its run goes on.
    let mut session = Session::new();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    let before = session.work(run, 2);
    session.apply(Some(run), 3, summary_started(invocation));
    session.apply(Some(run), 4, summary_finished(invocation, landed()));
    assert_eq!(session.rows(), ["work", "compacting (summary)"]);
    session.work(run, 5);
    assert_eq!(session.rows(), ["work", "work"]);
    assert!(!session.state.is_compacting());
    // With nothing between them, its work is one fold again.
    assert!(session.fold(before).live);

    // As its run ends, and as another compaction starts.
    let mut session = Session::new();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    session.apply(Some(run), 2, summary_started(invocation));
    session.apply(Some(run), 3, summary_finished(invocation, landed()));
    assert!(session.state.is_compacting());
    session.apply(Some(run), 4, run_finished());
    assert!(session.rows().is_empty());
    assert!(!session.state.is_compacting());
    let mut session = Session::new();
    let first = InternalAgentInvocationId::new_v7();
    let second = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    session.apply(Some(run), 2, summary_started(first));
    session.apply(Some(run), 3, summary_finished(first, landed()));
    session.apply(Some(run), 4, summary_started(second));
    assert_eq!(session.rows(), ["compacting (summary)"]);

    // Outside a run, a summary that landed ends at once: nothing may follow.
    let mut session = Session::new();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, summary_started(invocation));
    session.apply(Some(run), 2, summary_finished(invocation, landed()));
    assert!(session.rows().is_empty());
    assert!(!session.state.is_compacting());

    // A summary that outlives its run (a server-side compaction's) is
    // still in progress after the run's end.
    let mut session = Session::new();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    session.work(run, 2);
    session.apply(Some(run), 3, summary_started(invocation));
    session.apply(Some(run), 4, run_finished());
    assert_eq!(session.rows(), ["work", "compacting (summary)"]);
    assert!(session.state.is_compacting());
}

#[test]
fn the_compaction_is_last_only_while_its_row_is_the_newest_shown() {
    let mut session = Session::new();
    let run = RunId::new_v7();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    session.work(run, 2);
    assert!(!session.state.compaction_is_last(EventLevel::Info));
    session.apply(Some(run), 3, summary_started(invocation));
    assert!(session.state.compaction_is_last(EventLevel::Info));
    // The run works on beside a summary of a server-side compaction.
    session.work(run, 4);
    assert!(!session.state.compaction_is_last(EventLevel::Info));
}

/// The jobs the row of the compaction in progress shows.
fn jobs(session: &Session) -> Vec<rows::CompactionJob> {
    session
        .state
        .transcript
        .iter()
        .find_map(|item| match item {
            TranscriptItem::Compacting {
                id, source, native, ..
            } => Some(rows::compacting_jobs(
                source,
                native.as_ref(),
                session.state.compaction_summary_landed(*id),
            )),
            _ => None,
        })
        .expect("a compaction in progress")
}

fn provider(id: &str) -> cookie_agent_protocol::ProviderId {
    cookie_agent_protocol::ProviderId::new(id).unwrap()
}

#[test]
fn a_compaction_in_progress_shows_each_job_and_when_it_is_done() {
    use rows::CompactionJob::{BackupSummary, NativeWindow, Summary};
    let run = RunId::new_v7();

    // A native call beside the summary: two jobs, each done on its own.
    let mut session = Session::new();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    session.work(run, 2);
    session.live(3, native_started());
    let native = |done| NativeWindow {
        provider: provider("test"),
        done,
    };
    assert_eq!(
        jobs(&session),
        [native(false), BackupSummary { done: false }]
    );
    session.apply(Some(run), 4, summary_started(invocation));
    assert_eq!(
        jobs(&session),
        [native(false), BackupSummary { done: false }]
    );
    session.live(5, native_finished());
    assert_eq!(
        jobs(&session),
        [native(true), BackupSummary { done: false }]
    );
    session.apply(Some(run), 6, summary_finished(invocation, landed()));
    assert_eq!(jobs(&session), [native(true), BackupSummary { done: true }]);

    // The native call can start after the summary.
    let mut session = Session::new();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    session.apply(Some(run), 2, summary_started(invocation));
    assert_eq!(jobs(&session), [Summary { done: false }]);
    session.live(3, native_started());
    assert_eq!(
        jobs(&session),
        [native(false), BackupSummary { done: false }]
    );

    // A summary alone is one job.
    let mut session = Session::new();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    session.apply(Some(run), 2, summary_started(invocation));
    session.apply(Some(run), 3, summary_finished(invocation, landed()));
    assert_eq!(jobs(&session), [Summary { done: true }]);
}

#[test]
fn a_checkpoint_without_the_window_a_native_call_was_making_names_the_call_failed() {
    let run = RunId::new_v7();
    let failed_native = |session: &Session| {
        session
            .state
            .transcript
            .iter()
            .find_map(|item| match item {
                TranscriptItem::Compaction { failed_native, .. } => Some(failed_native.clone()),
                _ => None,
            })
            .expect("a compaction")
    };
    // The native call ran beside the summary; the checkpoint holds no
    // window.
    let mut session = Session::new();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    session.live(2, native_started());
    session.apply(Some(run), 3, summary_started(invocation));
    session.live(4, native_finished());
    session.apply(Some(run), 5, summary_finished(invocation, landed()));
    session.apply(Some(run), 6, checkpoint());
    assert_eq!(failed_native(&session), Some(provider("test")));

    // No native call: nothing failed.
    let mut session = Session::new();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    session.apply(Some(run), 2, summary_started(invocation));
    session.apply(Some(run), 3, summary_finished(invocation, landed()));
    session.apply(Some(run), 4, checkpoint());
    assert_eq!(failed_native(&session), None);

    // The window came: nothing failed.
    let mut session = Session::new();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    session.live(2, native_started());
    session.apply(Some(run), 3, summary_started(invocation));
    session.apply(Some(run), 4, summary_finished(invocation, landed()));
    session.apply(
        Some(run),
        5,
        with_window(checkpoint(), window_for("test", "test", None)),
    );
    assert_eq!(failed_native(&session), None);
}

#[test]
fn a_failed_summary_leaves_a_failed_row_in_its_place_that_offers_a_retry_when_idle() {
    let run = RunId::new_v7();
    let failed = InternalAgentOutcome::Failed {
        failure: cookie_agent_protocol::InternalAgentFailure {
            code: SafeCode::new("model_failure").unwrap(),
            message: cookie_agent_protocol::SafeErrorMessage::new("timed out").unwrap(),
            retryable: false,
            model_error: None,
        },
    };
    let mut session = Session::new();
    let invocation = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 1, run_started());
    session.work(run, 2);
    session.state.context_tokens = Some(182_000);
    session.apply(Some(run), 3, summary_started(invocation));
    let row = session.id_of(compacting);
    session.apply(Some(run), 4, summary_finished(invocation, failed.clone()));
    assert_eq!(session.rows(), ["work", "other"]);
    assert!(!session.state.is_compacting());
    let failed_row = |session: &Session| {
        session
            .state
            .transcript
            .iter()
            .find_map(|item| match item {
                TranscriptItem::CompactionFailed { id, tokens, .. } => Some((*id, *tokens)),
                _ => None,
            })
            .expect("a failed row")
    };
    // In place of its row, with the size the session goes on at.
    assert_eq!(failed_row(&session), (row, Some(182_000)));
    // No retry while the run goes on; once it ended, the row offers one.
    assert!(!session.state.compaction_retry_offered(row));
    session.apply(Some(run), 5, run_finished());
    assert!(session.state.compaction_retry_offered(row));
    // A later compaction takes the offer over.
    let next = InternalAgentInvocationId::new_v7();
    session.apply(Some(run), 6, summary_started(next));
    assert!(!session.state.compaction_retry_offered(row));
    session.apply(Some(run), 7, summary_finished(next, failed));
    let rows = session
        .state
        .transcript
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::CompactionFailed { id, .. } => Some(*id),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 2);
    assert!(!session.state.compaction_retry_offered(rows[0]));
    assert!(session.state.compaction_retry_offered(rows[1]));
}

/// A window of `provider`/`model`, recording a server-side compaction
/// when `format` says so.
fn window_for(
    provider: &str,
    model: &str,
    format: Option<&str>,
) -> cookie_agent_protocol::CheckpointNativeWindow {
    let payload = match format {
        Some(format) => serde_json::json!({"format": format, "item": {}}),
        None => serde_json::json!([{"type": "compaction"}]),
    };
    cookie_agent_protocol::CheckpointNativeWindow {
        window: cookie_agent_protocol::NativeContextWindow::new(
            SafeCode::new("openai-responses").unwrap(),
            Sha256Digest::of_bytes(b"selection"),
            cookie_agent_protocol::NativeContextScope {
                provider_id: provider_id_of(provider),
                model_id: cookie_agent_protocol::ProviderModelId::new(model).unwrap(),
                resource_id: SafeDisplayText::new("resource").unwrap(),
            },
            payload,
        )
        .unwrap(),
        source_through_seq: 2,
    }
}

fn provider_id_of(id: &str) -> cookie_agent_protocol::ProviderId {
    provider(id)
}

fn with_window(
    payload: EventPayload,
    window: cookie_agent_protocol::CheckpointNativeWindow,
) -> EventPayload {
    let EventPayload::ContextCheckpointCommitted { mut commit } = payload else {
        unreachable!()
    };
    if let ContextCheckpoint::InternalSummary { native, .. } = &mut commit.checkpoint {
        *native = Some(window);
    }
    EventPayload::ContextCheckpointCommitted { commit }
}

fn commit_of(payload: EventPayload) -> ContextCheckpointCommit {
    let EventPayload::ContextCheckpointCommitted { commit } = payload else {
        unreachable!()
    };
    commit
}

fn selection(model: &str, variant: Option<&str>) -> cookie_agent_protocol::ModelSelection {
    serde_json::from_value(serde_json::json!({"model": model, "variant": variant}))
        .expect("selection")
}

#[test]
fn the_divider_says_what_the_current_model_continues_from() {
    use rows::{CompactionContinuation, CompactionLabel, SummaryLink, compaction_divider};
    let native = commit_of(with_window(
        checkpoint(),
        window_for("openai", "gpt-5.2", None),
    ));

    // The window's own model, in any variant, reads the window; the
    // summary is its backup. So does a client that does not know the
    // model.
    for current in [
        Some(selection("openai/gpt-5.2", None)),
        Some(selection("openai/gpt-5.2", Some("high"))),
        None,
    ] {
        let divider = compaction_divider(&native, current.as_ref(), None);
        assert_eq!(
            divider.continuation,
            CompactionContinuation::Window {
                provider: provider("openai")
            }
        );
        assert_eq!(divider.summary, SummaryLink::Backup);
        assert_eq!(divider.label, CompactionLabel::Compacted);
    }

    // Another model, or the same model ID at another provider, reads the
    // summary.
    for current in [
        "anthropic/claude-sonnet-5.5",
        "gateway/gpt-5.2",
        "openai/gpt-5.1",
    ] {
        let divider = compaction_divider(&native, Some(&selection(current, None)), None);
        assert_eq!(
            divider.continuation,
            CompactionContinuation::SummaryNotWindow {
                provider: provider("openai"),
                window_model: cookie_agent_protocol::ModelKey::new(
                    provider("openai"),
                    cookie_agent_protocol::ProviderModelId::new("gpt-5.2").unwrap()
                )
                .unwrap(),
            }
        );
        assert_eq!(divider.summary, SummaryLink::Summary);
    }

    // No window: the summary alone, or after a native call that failed.
    let summary = commit_of(checkpoint());
    let divider = compaction_divider(&summary, Some(&selection("openai/gpt-5.2", None)), None);
    assert_eq!(divider.continuation, CompactionContinuation::Summary);
    assert_eq!(divider.summary, SummaryLink::Summary);
    let divider = compaction_divider(
        &summary,
        Some(&selection("openai/gpt-5.2", None)),
        Some(&provider("openai")),
    );
    assert_eq!(
        divider.continuation,
        CompactionContinuation::SummaryNativeFailed {
            provider: provider("openai")
        }
    );
    assert_eq!(divider.summary, SummaryLink::Summary);

    // The server compacted inside a turn: its model reads the server's
    // compaction, another the summary.
    let in_stream = commit_of(with_window(
        checkpoint(),
        window_for(
            "chatgpt",
            "gpt-5.2",
            Some("oven.openai.responses.in_stream_compaction.v1"),
        ),
    ));
    let divider = compaction_divider(&in_stream, Some(&selection("chatgpt/gpt-5.2", None)), None);
    assert_eq!(divider.label, CompactionLabel::ByServer);
    assert_eq!(
        divider.continuation,
        CompactionContinuation::ServerCompaction
    );
    assert_eq!(divider.summary, SummaryLink::Backup);
    let divider = compaction_divider(
        &in_stream,
        Some(&selection("anthropic/claude-sonnet-5.5", None)),
        None,
    );
    assert!(matches!(
        divider.continuation,
        CompactionContinuation::SummaryNotWindow { .. }
    ));
    assert_eq!(divider.summary, SummaryLink::Summary);

    // A window alone, as builds before 1.29.0 wrote, has no summary.
    let mut legacy = native.clone();
    legacy.checkpoint = ContextCheckpoint::NativeWindow {
        window: window_for("openai", "gpt-5.2", None).window,
    };
    let divider = compaction_divider(&legacy, Some(&selection("openai/gpt-5.2", None)), None);
    assert_eq!(divider.summary, SummaryLink::None);
}

#[test]
fn the_session_s_current_model_follows_its_settings() {
    let mut session = Session::new();
    assert!(session.state.current_model().is_none());
    let created = cookie_agent_protocol::RunSelection {
        agent: cookie_agent_protocol::AgentId::new("primary").unwrap(),
        model: selection("openai/gpt-5.2", None),
        preset: None,
        acp_runtime: None,
    };
    session.state.creation_selection = Some(created.clone());
    assert_eq!(
        session.state.current_model(),
        Some(&selection("openai/gpt-5.2", None))
    );
    let picked = cookie_agent_protocol::RunSelection {
        model: selection("anthropic/claude-sonnet-5.5", None),
        ..created
    };
    session.state.settings.model = Some(cookie_agent_protocol::SessionModelSettings {
        selection: picked,
        choice: None,
        settled_fallback: false,
    });
    assert_eq!(
        session.state.current_model(),
        Some(&selection("anthropic/claude-sonnet-5.5", None))
    );
}

/// A checkpoint whose summary carries memory takes the memory turn out of the
/// model's context, so the next snapshot shows as a row even when it reads
/// the same; under one that pins memory it does not.
#[test]
fn a_snapshot_after_a_checkpoint_that_summarized_memory_shows_again() {
    let loaded = || EventPayload::MemoryLoaded {
        snapshot: cookie_agent_protocol::MemorySnapshot {
            agent: Some(cookie_agent_protocol::MemorySnapshotAgent {
                agent: cookie_agent_protocol::AgentId::new("reviewer").unwrap(),
                memory: Some(cookie_agent_protocol::MemorySnapshotMemory {
                    description: "Reviews".into(),
                    keywords: Vec::new(),
                    body: "Prefers small diffs.".into(),
                    status: cookie_agent_protocol::MemoryDocumentStatus::default(),
                }),
                omitted: false,
                listed: None,
            }),
            ..cookie_agent_protocol::MemorySnapshot::default()
        },
        in_place: false,
    };
    let memory_rows = |state: &SessionState| {
        state
            .transcript
            .iter()
            .filter(|item| {
                matches!(item, TranscriptItem::ModelInput { kind, .. }
                    if *kind == crate::model_input::ModelInputKind::Memory)
            })
            .count()
    };
    for (memory_in_summary, rows) in [(false, 1), (true, 2)] {
        let mut session = Session::new();
        let run = RunId::new_v7();
        session.apply(Some(run), 1, loaded());
        let mut commit = commit_of(checkpoint());
        commit.memory_in_summary = memory_in_summary;
        session.apply(
            Some(run),
            3,
            EventPayload::ContextCheckpointCommitted { commit },
        );
        session.apply(Some(run), 4, loaded());
        assert_eq!(memory_rows(&session.state), rows, "{memory_in_summary}");
    }
}
