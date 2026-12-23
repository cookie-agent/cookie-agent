//! A session's history as the display view holds it (client protocol
//! 1.59.0, `docs/site/specs/session-storage-v3.md` section 3).
//!
//! A client that asks for the display view opens a session at its newest
//! messages: the daemon answers with the newest runs, the header events the
//! session's state depends on, and what it left out (older history, and a
//! gap inside a run larger than its budget). The store keeps those events,
//! the live events after them in the display view, and the live-only output
//! still in flight, and folds them again whenever older history arrives or
//! a cut tool result is read whole: the display events are small, so a
//! fold is cheaper than a reducer that can prepend.
//!
//! The fold starts from the header: its events are reduced into a scratch
//! projection whose latest-wins state (agent, model, ACP settings, tools,
//! goal, attachments, hold, queued inputs) seeds the projection the held
//! events then reduce onto, so no row of an older event shows and no older
//! setting overrides a newer one.
//!
//! A session watched for long drops its oldest runs again once it holds
//! many more events than an opened one ([`StateStore::trim_history`]): they
//! become older history, read back by the same pages.

use std::{
    collections::{BTreeMap, HashSet, btree_map::Entry},
    sync::Arc,
};

use cookie_agent_protocol::{
    CutOutput, EventPayload, EventReadParams, EventsPageParams, EventsView, HistoryGap, PageHeader,
    RunId, SafeDisplayText, SessionId, StoredEvent, ToolCallId, TransientEvent,
};
use cookie_agent_protocol_transport::{EventsPage, ReplayWindow};

use crate::{
    BusyCounts, EventLevel, Replayed, SessionState, StateStore, TranscriptItem,
    push_unknown_event_row,
    reduce::{push_item, reduce_event_from, reduce_transient},
    transcript_mode::{TranscriptMode, shown_rows},
};

/// A tool result the display view cut: the call shows the result's first
/// bytes until it is read whole with `event.read`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CutResult {
    /// The `tool_call_terminated` event's sequence.
    pub seq: u64,
    /// The whole result's size in bytes.
    pub bytes: u64,
    pub state: CutState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CutState {
    /// Only its first bytes are here.
    Cut,
    /// Its read is in flight.
    Loading,
    /// Its read failed, for this reason; it can be tried again.
    Failed(String),
}

/// What of a session's history the display view has not loaded: the
/// transcript shows a [`TranscriptItem::History`] row for each. Default
/// when the projection holds the session's whole history.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HistoryState {
    /// History before this sequence is not loaded.
    pub older_cursor: Option<u64>,
    /// Display events left out inside the newest run.
    pub gap: Option<HistoryGap>,
    /// The `before` of the page being read.
    pub loading: Option<u64>,
    /// Why the last page could not be read.
    pub failed: Option<String>,
}

/// Identifies one `event.page` read, including retries of the same cursor.
/// Carry it with the RPC and return it unchanged with the answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HistoryPageRead {
    session_id: SessionId,
    before: u64,
    id: ReadId,
}

/// Identifies one `event.read` for a cut tool result. Carry it with the RPC
/// and return it unchanged with the answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CutResultRead {
    session_id: SessionId,
    call_id: ToolCallId,
    seq: u64,
    id: ReadId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ReadId {
    generation: u64,
    // A rebuild or a retry can ask for the same cursor/call in the same
    // generation. The serial survives replacement of the held history.
    serial: u64,
}

impl ReadId {
    fn next(serial: &mut u64, generation: u64) -> Self {
        *serial = serial.wrapping_add(1);
        Self {
            generation,
            serial: *serial,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ReadState {
    Loading(ReadId),
    Failed(String),
}

/// A session's held history (see the module docs).
#[derive(Clone, Debug, Default)]
pub(crate) struct HeldHistory {
    /// The settings before the oldest held event.
    header: Vec<StoredEvent>,
    /// Every held event by sequence, in the display view.
    events: BTreeMap<u64, Replayed>,
    /// Live-only output whose durable successor has not arrived.
    in_flight: Vec<TransientEvent>,
    /// Latest message-only progress per call, if newer than its last display
    /// delta. Unlike the ordered deltas, these status replacements can fold
    /// after all the other live output.
    progress: BTreeMap<ToolCallId, ToolProgress>,
    /// The held results the view cut, by sequence: the call and the whole
    /// result's size.
    cut: BTreeMap<u64, (ToolCallId, u64)>,
    older_cursor: Option<u64>,
    gap: Option<HistoryGap>,
    /// The page of history the reduced transcript is reading, which may
    /// take several reads.
    page: Option<Page>,
    /// Reads belong to this held window, not to a (replaceable) projection.
    page_read: Option<(u64, ReadState)>,
    cut_reads: BTreeMap<(ToolCallId, u64), ReadState>,
}

#[derive(Clone, Debug)]
struct ToolProgress {
    run_id: Option<RunId>,
    timestamp: jiff::Timestamp,
    message: SafeDisplayText,
}

/// A page of history in the reduced transcript: the reads go on until it
/// shows as many rows as its first read shows in the full mode, a fold's
/// work counting one row, or [`PAGE_READS`] reads.
#[derive(Clone, Copy, Debug, Default)]
struct Page {
    /// The rows shown in the full mode before the page.
    full: usize,
    /// The rows shown in the reduced mode before the page.
    reduced: usize,
    /// The rows the page is to show: what its first read showed in the
    /// full mode, once that read went in.
    target: Option<usize>,
    /// Its reads so far.
    reads: u32,
    /// It reads the gap inside the newest run, which a fold shows: opened
    /// to show that work. A page of older history, and the window's, go on
    /// with older history, the rows the reduced mode shows.
    gap: bool,
}

/// The most reads one page of the reduced transcript takes.
pub const PAGE_READS: u32 = 8;

/// What a trim leaves at least ([`StateStore::trim_history`]): about the
/// most events a window and its [`PAGE_READS`] pages hold, so a trimmed
/// session holds what a reopened one would, and runs enough to fill the view
/// when each one's work is folded into a row.
const TRIM_KEEPS_EVENTS: usize = 2_000;
const TRIM_KEEPS_RUNS: usize = 5;
/// The fewest events worth a trim, which folds everything kept again.
const TRIM_DROPS_EVENTS: usize = 2_000;

impl HeldHistory {
    /// The history a newest-first replay delivered.
    pub(crate) fn from_window(
        window: ReplayWindow,
        cut: &[CutOutput],
        events: Vec<Replayed>,
    ) -> Self {
        let mut held = Self {
            header: window.header,
            older_cursor: window.older_cursor,
            gap: window.gap,
            // The window opens as the first read of a page.
            page: Some(Page {
                reads: 1,
                ..Page::default()
            }),
            ..Self::default()
        };
        held.extend(events, cut);
        held
    }

    /// Holds display events a replay or a page delivered, with the results
    /// among them the view cut. An event already held stays as it is.
    fn extend(&mut self, events: Vec<Replayed>, cut: &[CutOutput]) {
        for event in events {
            let seq = event.seq();
            let Entry::Vacant(slot) = self.events.entry(seq) else {
                continue;
            };
            if let Some(output) = cut.iter().find(|output| output.seq == seq)
                && let Replayed::Event(event) = &event
                && let EventPayload::ToolCallTerminated { termination } = &event.payload
            {
                self.cut
                    .insert(seq, (termination.tool_call_id, output.bytes));
            }
            slot.insert(event);
        }
    }

    /// Holds a forward replay, including durable successors to live tool
    /// progress that arrived before the disconnect.
    pub(crate) fn extend_catch_up(&mut self, events: &[Replayed], cut: &[CutOutput]) {
        for event in events {
            if let Replayed::Event(event) = event
                && matches!(
                    event.payload,
                    EventPayload::ToolCallTerminated { .. } | EventPayload::RunFinished { .. }
                )
            {
                self.settle(event.run_id, &event.payload);
            }
        }
        self.extend(events.to_vec(), cut);
    }

    /// Holds a live event, its tool result cut as the display view cuts
    /// it, and drops the live-only output it supersedes. It is otherwise
    /// held whole: a fold then builds the rows the live projection built.
    pub(crate) fn hold_live(&mut self, event: &StoredEvent) {
        self.settle(event.run_id, &event.payload);
        let (event, cut) = match cookie_agent_protocol::display_view::cut_result(event) {
            Some((event, cut)) => (event, Some(cut)),
            None => (event.clone(), None),
        };
        self.extend(vec![Replayed::Event(Box::new(event))], cut.as_slice());
    }

    pub(crate) fn hold_unknown(&mut self, event: cookie_agent_protocol::UnknownEvent) {
        self.events
            .entry(event.seq)
            .or_insert(Replayed::Unknown(Box::new(event)));
    }

    /// Holds live-only output the projection applied, until the durable
    /// event that supersedes it.
    pub(crate) fn hold_transient(&mut self, event: &TransientEvent) {
        self.settle_transient(&event.payload);
        if let EventPayload::ToolCallProgress {
            tool_call_id,
            display,
            message,
        } = &event.payload
        {
            if display.is_none() {
                self.progress.insert(
                    *tool_call_id,
                    ToolProgress {
                        run_id: event.run_id,
                        timestamp: event.timestamp,
                        message: message.clone(),
                    },
                );
                return;
            }
            // A progress event always replaces the message (even with an
            // empty one). Keep its delta in arrival order, but don't replay
            // an older message-only update on top of it.
            self.progress.remove(tool_call_id);
        }
        self.in_flight.push(event.clone());
    }

    /// Drops the live-only output a durable event supersedes: a committed
    /// or abandoned attempt's, a terminated call's, a finished internal
    /// agent's, a finished compaction's, and a finished run's.
    fn settle(&mut self, run_id: Option<RunId>, payload: &EventPayload) {
        match payload {
            EventPayload::ToolCallTerminated { termination } => {
                self.progress.remove(&termination.tool_call_id);
            }
            EventPayload::RunFinished { .. } if run_id.is_some() => {
                self.progress.retain(|_, held| held.run_id != run_id);
            }
            _ => {}
        }
        self.in_flight
            .retain(|held| match (payload, &held.payload) {
                (
                    EventPayload::ModelTurnCommitted { attempt_id, .. }
                    | EventPayload::AttemptAbandoned { attempt_id, .. },
                    EventPayload::TextDelta {
                        attempt_id: held, ..
                    }
                    | EventPayload::ReasoningDelta {
                        attempt_id: held, ..
                    },
                ) => attempt_id != held,
                (
                    EventPayload::ToolCallTerminated { termination },
                    EventPayload::ToolCallProgress { tool_call_id, .. },
                ) => termination.tool_call_id != *tool_call_id,
                (
                    EventPayload::ToolCallTerminated { termination },
                    EventPayload::AcpLiveUpdate { update },
                ) => {
                    update.context.is_some()
                        || update
                            .tool_presentation
                            .as_ref()
                            .is_none_or(|held| held.tool_call_id != termination.tool_call_id)
                }
                (
                    EventPayload::InternalAgentFinished { invocation_id, .. },
                    EventPayload::InternalAgentTextDelta {
                        invocation_id: held,
                        ..
                    },
                ) => invocation_id != held,
                (EventPayload::RunFinished { .. }, _) => run_id.is_none() || held.run_id != run_id,
                _ => true,
            });
    }

    /// The output a live-only event ends: a finished compaction drops the
    /// started one it follows, and an ACP agent's live state the values it
    /// replaces.
    fn settle_transient(&mut self, payload: &EventPayload) {
        match payload {
            EventPayload::NativeCompactionFinished { .. } => self.in_flight.retain(|held| {
                !matches!(held.payload, EventPayload::NativeCompactionStarted { .. })
            }),
            EventPayload::AcpLiveUpdate { update } => self.in_flight.retain(|held| {
                let EventPayload::AcpLiveUpdate { update: held } = &held.payload else {
                    return true;
                };
                let context = held.context.is_some() && update.context.is_none();
                let presentation = held.tool_presentation.as_ref().is_some_and(|held| {
                    update
                        .tool_presentation
                        .as_ref()
                        .is_none_or(|new| new.tool_call_id != held.tool_call_id)
                });
                context || presentation
            }),
            _ => {}
        }
    }

    /// The sequence the next page of history ends before, if `before` names
    /// a part of it not loaded: the gap's or the older history's.
    fn wants(&self, before: u64) -> bool {
        self.gap.is_some_and(|gap| gap.before_seq == before) || self.older_cursor == Some(before)
    }

    /// Holds a page of history read before `before`.
    fn add_page(&mut self, before: u64, page: EventsPage) {
        let first = page.events.first().map(|event| event.seq);
        let events = page
            .events
            .into_iter()
            .map(|event| match event.into_known() {
                Ok(event) => Replayed::Event(Box::new(event)),
                Err(unknown) => Replayed::Unknown(Box::new(unknown)),
            })
            .collect::<Vec<_>>();
        let shown = events.len() as u64;
        self.extend(events, &page.cut);
        if self.older_cursor == Some(before) {
            self.older_cursor = page.older_cursor;
            self.header = match page.header_kind {
                PageHeader::Delta => cookie_agent_protocol::display_view::merge_header(
                    std::mem::take(&mut self.header),
                    page.header,
                    page.older_cursor,
                ),
                PageHeader::Full | PageHeader::None => page.header,
            };
        } else if let Some(gap) = self.gap.filter(|gap| gap.before_seq == before) {
            // The page reached the run's start, or the log's: nothing is
            // left out between them any more.
            self.gap = match (page.older_cursor, first) {
                (Some(_), Some(first)) if first > gap.after_seq + 1 => Some(HistoryGap {
                    after_seq: gap.after_seq,
                    before_seq: first,
                    skipped: gap.skipped.saturating_sub(shown),
                }),
                _ => None,
            };
        }
    }

    /// Drops the oldest whole runs beyond what a trim keeps, leaving what a
    /// window starting at the oldest run kept would hold. Whether it did.
    fn trim(&mut self) -> bool {
        if self.events.len() < TRIM_KEEPS_EVENTS + TRIM_DROPS_EVENTS {
            return false;
        }
        let mut runs = 0;
        let start = self
            .events
            .values()
            .rev()
            .enumerate()
            .filter(|(_, held)| {
                matches!(held, Replayed::Event(event)
                    if matches!(event.payload, EventPayload::RunStarted { .. }))
            })
            .find_map(|(newer, held)| {
                runs += 1;
                (newer + 1 >= TRIM_KEEPS_EVENTS && runs >= TRIM_KEEPS_RUNS)
                    .then(|| (newer + 1, held.seq()))
            });
        let Some((kept, start)) = start else {
            return false;
        };
        if self.events.len() - kept < TRIM_DROPS_EVENTS {
            return false;
        }
        let kept = self.events.split_off(&start);
        let dropped = std::mem::replace(&mut self.events, kept);
        // Live events come with the bookkeeping a window leaves out.
        self.events.retain(|_, held| match held {
            Replayed::Event(event) => {
                !cookie_agent_protocol::display_view::leaves_out(&event.payload)
            }
            Replayed::Unknown(_) => true,
        });
        let before = std::mem::take(&mut self.header)
            .into_iter()
            .map(Arc::new)
            .chain(dropped.into_values().filter_map(|held| match held {
                Replayed::Event(event) => Some(Arc::new(*event)),
                Replayed::Unknown(_) => None,
            }))
            .collect::<Vec<_>>();
        self.header = cookie_agent_protocol::display_view::state_events(&before)
            .into_iter()
            .map(Arc::unwrap_or_clone)
            .collect();
        self.older_cursor = Some(start);
        self.gap = self.gap.filter(|gap| gap.before_seq > start);
        self.cut = self.cut.split_off(&start);
        self.cut_reads.retain(|(_, seq), _| *seq >= start);
        self.page = None;
        self.page_read = None;
        true
    }

    /// Whether an answer to a read is still to come.
    fn is_reading(&self) -> bool {
        self.page_read
            .iter()
            .map(|(_, read)| read)
            .chain(self.cut_reads.values())
            .any(|read| matches!(read, ReadState::Loading(_)))
    }

    /// The projection the held history folds to (see the module docs).
    /// Its rows keep their ids from fold to fold: an item's id derives
    /// from the event that pushed it (`push_item`).
    pub(crate) fn fold(&self, session_id: SessionId, generation: u64) -> SessionState {
        let first = self.events.keys().next().copied();
        let mut seed = SessionState {
            generation,
            ..SessionState::default()
        };
        for event in self
            .header
            .iter()
            .filter(|event| first.is_none_or(|first| event.seq < first))
        {
            reduce_event_from(
                &mut seed,
                session_id,
                event.run_id,
                event.seq,
                event.timestamp,
                event.origin.clone(),
                event.payload.clone(),
            );
        }
        let mut state = SessionState::seeded(seed);
        let first_time = self
            .events
            .values()
            .next()
            .map_or_else(jiff::Timestamp::now, Replayed::timestamp);
        if let Some(before) = self.older_cursor {
            push_item(&mut state, first_time, |id| TranscriptItem::History {
                id,
                version: 0,
                before,
                skipped: None,
                older: None,
                loading: false,
                failed: None,
            });
        }
        let mut gap = self.gap;
        for held in self.events.values() {
            if let Some(open) = gap
                && held.seq() >= open.before_seq
            {
                // Right after the row of older history, with nothing a
                // transcript shows between them (a run no message of the
                // user's started), the two rows would read as one twice:
                // this row stands for both, as it is read first, and the
                // older one comes back once it is read.
                let mut older_before = None;
                if let Some(older) = state
                    .transcript
                    .iter()
                    .position(|item| matches!(item, TranscriptItem::History { skipped: None, .. }))
                    && state.transcript[older + 1..].iter().all(|item| {
                        matches!(item, TranscriptItem::Event { level, .. } if *level < crate::EventLevel::Warning)
                    })
                {
                    older_before = self.older_cursor;
                    let removed = state.transcript.remove(older);
                    state.busy.removed(&removed);
                    state.item_times.remove(&removed.id());
                    for message in state.producer_messages.values_mut() {
                        if message.transcript_index > older {
                            message.transcript_index -= 1;
                        }
                    }
                }
                push_item(&mut state, held.timestamp(), |id| TranscriptItem::History {
                    id,
                    version: 0,
                    before: open.before_seq,
                    skipped: Some(open.skipped),
                    older: older_before,
                    loading: false,
                    failed: None,
                });
                gap = None;
            }
            state.last_seq = held.seq();
            match held {
                Replayed::Event(event) => reduce_event_from(
                    &mut state,
                    session_id,
                    event.run_id,
                    event.seq,
                    event.timestamp,
                    event.origin.clone(),
                    event.payload.clone(),
                ),
                Replayed::Unknown(event) => push_unknown_event_row(&mut state, event),
            }
        }
        for (seq, (call, bytes)) in &self.cut {
            if let Some(tool) = state.tools.get_mut(call) {
                tool.cut = Some(CutResult {
                    seq: *seq,
                    bytes: *bytes,
                    state: self.cut_state(*call, *seq),
                });
            }
        }
        for transient in &self.in_flight {
            reduce_transient(&mut state, transient.timestamp, transient.payload.clone());
        }
        for (&tool_call_id, progress) in &self.progress {
            reduce_transient(
                &mut state,
                progress.timestamp,
                EventPayload::ToolCallProgress {
                    tool_call_id,
                    message: progress.message.clone(),
                    display: None,
                },
            );
        }
        // A fold is durable history: it restores no unsent input.
        state.voided_inputs.clear();
        state.history = HistoryState {
            older_cursor: self.older_cursor,
            gap: self.gap,
            loading: None,
            failed: None,
        };
        if self.page_read.is_some() {
            self.show_page_read(&mut state);
        }
        state
    }

    fn cut_state(&self, call_id: ToolCallId, seq: u64) -> CutState {
        match self.cut_reads.get(&(call_id, seq)) {
            Some(ReadState::Loading(_)) => CutState::Loading,
            Some(ReadState::Failed(error)) => CutState::Failed(error.clone()),
            None => CutState::Cut,
        }
    }

    /// Mirrors the page read onto the projection and its affected rows.
    fn show_page_read(&self, state: &mut SessionState) {
        let (loading, failure) = match &self.page_read {
            Some((before, ReadState::Loading(_))) => (Some(*before), None),
            Some((before, ReadState::Failed(error))) => (None, Some((*before, error))),
            None => (None, None),
        };
        let error = failure.map(|(_, error)| error);
        let mut changed =
            state.history.loading != loading || state.history.failed.as_ref() != error;
        state.history.loading = loading;
        state.history.failed = error.cloned();
        for item in &mut state.transcript {
            if let TranscriptItem::History {
                before,
                older,
                version,
                loading: shown_loading,
                failed: shown_failure,
                ..
            } = item
            {
                let matches = |cursor| cursor == *before || Some(cursor) == *older;
                let loading = loading.is_some_and(matches);
                let failure = failure
                    .filter(|(cursor, _)| matches(*cursor))
                    .map(|(_, error)| error);
                if *shown_loading != loading || shown_failure.as_ref() != failure {
                    *shown_loading = loading;
                    *shown_failure = failure.cloned();
                    *version = version.wrapping_add(1);
                    changed = true;
                }
            }
        }
        if changed {
            state.version = state.version.wrapping_add(1);
        }
    }

    /// Replaces the cut result at `seq` with the whole event.
    fn uncut(&mut self, event: StoredEvent) {
        self.cut.remove(&event.seq);
        self.events
            .insert(event.seq, Replayed::Event(Box::new(event)));
    }
}

impl SessionState {
    /// A fresh projection with the latest-wins state of `seed`, a scratch
    /// projection of the header events: what a fold of later events
    /// starts from.
    pub(crate) fn seeded(seed: SessionState) -> SessionState {
        SessionState {
            generation: seed.generation,
            created_at: seed.created_at,
            last_agent_activity: seed.last_agent_activity,
            active_run: seed.active_run,
            cwd_identity: seed.cwd_identity,
            context_tokens: seed.context_tokens,
            context_window: seed.context_window,
            cache_clock: seed.cache_clock,
            run_agent: seed.run_agent,
            inherited_models: seed.inherited_models,
            parent_session: seed.parent_session,
            system_prompt: seed.system_prompt,
            model_tools: seed.model_tools,
            model_deferred_tools: seed.model_deferred_tools,
            deferred_announcements: seed.deferred_announcements,
            deferred_tool_groups: seed.deferred_tool_groups,
            runtime_attachments: seed.runtime_attachments,
            goal: seed.goal,
            goal_revisions: seed.goal_revisions,
            acp: seed.acp,
            held: seed.held,
            queued_inputs: seed.queued_inputs,
            memory_turn: seed.memory_turn,
            agent_md_latest_run: seed.agent_md_latest_run,
            terminal_runs: seed.terminal_runs,
            ..SessionState::default()
        }
    }
}

impl StateStore {
    /// What the transcript of `session_id` has not loaded, when the display
    /// view holds it.
    #[must_use]
    pub fn holds_history(&self, session_id: SessionId) -> bool {
        self.histories.contains_key(&session_id)
    }

    /// Starts reading the history a [`TranscriptItem::History`] row with
    /// `before` stands for: the `event.page` request to send, whose answer
    /// goes to [`Self::apply_history_page`]. `None` when that history is
    /// loaded, or a page is being read.
    ///
    /// In the reduced `mode`, this read starts a page that
    /// [`Self::continue_history`] reads on.
    pub fn request_history(
        &mut self,
        session_id: SessionId,
        before: u64,
        mode: TranscriptMode,
    ) -> Option<(EventsPageParams, HistoryPageRead)> {
        let gap = self
            .histories
            .get(&session_id)
            .and_then(|held| held.gap)
            .is_some_and(|gap| gap.before_seq == before);
        let page = (mode == TranscriptMode::Reduced)
            .then(|| self.sessions.get(&session_id))
            .flatten()
            .map(|state| Page {
                full: shown_rows(state, TranscriptMode::Full),
                reduced: shown_rows(state, TranscriptMode::Reduced),
                target: None,
                reads: 1,
                gap,
            });
        let params = self.read_history(session_id, before)?;
        if let Some(held) = self.histories.get_mut(&session_id) {
            held.page = page;
        }
        Some(params)
    }

    /// The next read of the page of history the reduced transcript of
    /// `session_id` is reading, when the page shows fewer rows than its
    /// first read shows in the full mode and history remains; `None`, and
    /// the page ends, otherwise. A client calls it once a read went in, and
    /// once a newest-first window did; in the full `mode` a page is one read.
    /// A page that read the gap inside the newest run reads on there; any
    /// other reads older history, past a gap a fold hides.
    pub fn continue_history(
        &mut self,
        session_id: SessionId,
        mode: TranscriptMode,
    ) -> Option<(EventsPageParams, HistoryPageRead)> {
        let held = self.histories.get_mut(&session_id)?;
        let mut page = held.page.take()?;
        let state = self.sessions.get(&session_id)?;
        if matches!(held.page_read, Some((_, ReadState::Loading(_)))) {
            held.page = Some(page);
            return None;
        }
        if mode != TranscriptMode::Reduced
            || matches!(held.page_read, Some((_, ReadState::Failed(_))))
        {
            return None;
        }
        let target = *page.target.get_or_insert_with(|| {
            shown_rows(state, TranscriptMode::Full).saturating_sub(page.full)
        });
        let shown = shown_rows(state, TranscriptMode::Reduced).saturating_sub(page.reduced);
        if shown >= target || page.reads >= PAGE_READS {
            return None;
        }
        let gap = held.gap.filter(|_| page.gap).map(|gap| gap.before_seq);
        let before = gap.or(held.older_cursor)?;
        page.reads += 1;
        held.page = Some(page);
        self.read_history(session_id, before)
    }

    /// Starts the read of the history before `before` (see
    /// [`Self::request_history`]).
    fn read_history(
        &mut self,
        session_id: SessionId,
        before: u64,
    ) -> Option<(EventsPageParams, HistoryPageRead)> {
        if !self.can_read_history(session_id) {
            return None;
        }
        let held = self.histories.get_mut(&session_id)?;
        let state = self.sessions.get_mut(&session_id)?;
        if !held.wants(before) || matches!(held.page_read, Some((_, ReadState::Loading(_)))) {
            return None;
        }
        let id = ReadId::next(&mut self.history_read_serial, state.generation);
        held.page_read = Some((before, ReadState::Loading(id)));
        held.show_page_read(state);
        // Older history replaces the header this holds, which the answer
        // needs to send only what changes of; a gap's page leaves it.
        let header = if held.older_cursor == Some(before) {
            PageHeader::Delta
        } else {
            PageHeader::None
        };
        Some((
            EventsPageParams {
                session: session_id,
                before,
                view: EventsView::Display,
                max_bytes: None,
                header,
            },
            HistoryPageRead {
                session_id,
                before,
                id,
            },
        ))
    }

    fn can_read_history(&self, session_id: SessionId) -> bool {
        !self.awaiting_rebuild.contains(&session_id)
            && !self.quarantined_sessions.contains(&session_id)
            && self
                .replays
                .get(&session_id)
                .is_none_or(|replay| matches!(replay.staged, crate::Staged::CatchUp(_)))
    }

    /// A rewind or cursor-zero replay invalidates reads against the old
    /// window, even before the rebuilt projection is ready to show.
    pub(crate) fn cancel_history_reads(&mut self, session_id: SessionId) {
        let Some(held) = self.histories.get_mut(&session_id) else {
            return;
        };
        held.page = None;
        let had_page_read = held.page_read.take().is_some();
        let cut_reads = std::mem::take(&mut held.cut_reads);
        if let Some(state) = self.sessions.get_mut(&session_id) {
            if had_page_read {
                held.show_page_read(state);
            }
            for ((call_id, seq), _) in cut_reads {
                show_cut_read(state, call_id, seq, CutState::Cut);
            }
        }
    }

    /// The newest history of `session_id` not loaded: the gap inside its
    /// newest run first, then older history. For a client that loads
    /// history as the user scrolls up.
    #[must_use]
    pub fn next_history(&self, session_id: SessionId) -> Option<u64> {
        let held = self.histories.get(&session_id)?;
        held.gap.map(|gap| gap.before_seq).or(held.older_cursor)
    }

    /// The answer to [`Self::request_history`]'s request for `before`:
    /// the page is held and everything held folds again, or the failure
    /// shows on the row. An answer nothing waits for any more is dropped.
    /// Whether the page's rows went in: `false` for a failure and for an
    /// answer dropped.
    pub fn apply_history_page(
        &mut self,
        request: HistoryPageRead,
        page: Result<EventsPage, String>,
    ) -> bool {
        let HistoryPageRead {
            session_id,
            before,
            id,
        } = request;
        let Some(state) = self
            .sessions
            .get_mut(&session_id)
            .filter(|state| state.generation == id.generation)
        else {
            return false;
        };
        let Some(held) = self.histories.get_mut(&session_id) else {
            return false;
        };
        if held.page_read != Some((before, ReadState::Loading(id))) {
            return false;
        }
        match page {
            Ok(page) => {
                held.page_read = None;
                held.add_page(before, page);
                self.refold(session_id);
                true
            }
            Err(error) => {
                held.page_read = Some((before, ReadState::Failed(error)));
                held.show_page_read(state);
                false
            }
        }
    }

    /// Starts reading the whole result of `call_id`, which the display view
    /// cut: the `event.read` request to send, whose answer goes to
    /// [`Self::apply_cut_result`]. `None` when the call is not cut or its
    /// read is in flight.
    pub fn request_cut_result(
        &mut self,
        session_id: SessionId,
        call_id: ToolCallId,
    ) -> Option<(EventReadParams, CutResultRead)> {
        if !self.can_read_history(session_id) {
            return None;
        }
        let held = self.histories.get_mut(&session_id)?;
        let state = self.sessions.get_mut(&session_id)?;
        let seq = state.tools.get(&call_id)?.cut.as_ref()?.seq;
        let key = (call_id, seq);
        if held.cut.get(&seq).is_none_or(|(call, _)| *call != call_id)
            || matches!(held.cut_reads.get(&key), Some(ReadState::Loading(_)))
        {
            return None;
        }
        let id = ReadId::next(&mut self.history_read_serial, state.generation);
        held.cut_reads.insert(key, ReadState::Loading(id));
        show_cut_read(state, call_id, seq, CutState::Loading);
        Some((
            EventReadParams {
                session: session_id,
                seq,
            },
            CutResultRead {
                session_id,
                call_id,
                seq,
                id,
            },
        ))
    }

    /// The answer to [`Self::request_cut_result`]: the whole result
    /// replaces the cut one and the history folds again, or the failure
    /// shows on the call. An answer nothing waits for any more is dropped.
    pub fn apply_cut_result(
        &mut self,
        request: CutResultRead,
        read: Result<Option<StoredEvent>, String>,
    ) {
        let CutResultRead {
            session_id,
            call_id,
            seq,
            id,
        } = request;
        let Some(state) = self
            .sessions
            .get_mut(&session_id)
            .filter(|state| state.generation == id.generation)
        else {
            return;
        };
        let Some(held) = self.histories.get_mut(&session_id) else {
            return;
        };
        let key = (call_id, seq);
        if held.cut_reads.get(&key) != Some(&ReadState::Loading(id)) {
            return;
        }
        let whole = match read {
            Ok(Some(event))
                if event.session_id == session_id
                    && event.seq == seq
                    && matches!(
                        &event.payload,
                        EventPayload::ToolCallTerminated { termination }
                            if termination.tool_call_id == call_id
                    ) =>
            {
                Ok(event)
            }
            Ok(_) => Err("the session no longer holds this result".to_owned()),
            Err(error) => Err(error),
        };
        match whole {
            Ok(event) => {
                held.cut_reads.remove(&key);
                held.uncut(event);
                self.refold(session_id);
            }
            Err(error) => {
                show_cut_read(state, call_id, seq, CutState::Failed(error.clone()));
                held.cut_reads.insert(key, ReadState::Failed(error));
            }
        }
    }

    /// Drops the oldest runs of a session watched for long, as if it had
    /// just been opened: they become older history, which scrolling up reads
    /// again. A client calls it when a run of the session ends, unless the
    /// user is scrolled up, selecting text, or searching in it. Nothing
    /// happens while the session holds little, or while it runs, waits for
    /// something, or reads history. Whether it dropped any.
    pub fn trim_history(&mut self, session_id: SessionId) -> bool {
        if !self.can_evict(session_id) || !self.can_read_history(session_id) {
            return false;
        }
        let (Some(held), Some(state)) = (
            self.histories.get_mut(&session_id),
            self.sessions.get(&session_id),
        ) else {
            return false;
        };
        if held.is_reading()
            || !held.in_flight.is_empty()
            || !held.progress.is_empty()
            || !state.approvals.is_empty()
            || !state.questions.is_empty()
            || state.busy != BusyCounts::default()
            || !held.trim()
        {
            return false;
        }
        let warnings = state
            .transcript
            .iter()
            .filter(|item| {
                matches!(item, TranscriptItem::Event { level, .. } if *level >= EventLevel::Warning)
            })
            .filter_map(|item| Some((item.clone(), state.item_time(item.id())?)))
            .collect();
        self.refold(session_id);
        if let Some(state) = self.sessions.get_mut(&session_id) {
            keep_notices(state, warnings);
        }
        true
    }

    /// Folds `session_id`'s held history again and puts the result in place
    /// of its projection, keeping what no event holds: the background
    /// calls, the input owed to the composer, approvals a list added, the
    /// cursor, and the settings.
    pub(crate) fn refold(&mut self, session_id: SessionId) {
        let (Some(held), Some(previous)) = (
            self.histories.get_mut(&session_id),
            self.sessions.get_mut(&session_id),
        ) else {
            return;
        };
        let mut state = held.fold(session_id, previous.generation);
        // A call the fold left as it was keeps its revision, so the page
        // draws its row again only when it changed. One shown whole, as it
        // arrived live, stays whole, and so does complete content read.
        for (call_id, tool) in &mut state.tools {
            if let Some(before) = previous.tools.get(call_id) {
                if tool.cut.is_some() && before.cut.is_none() {
                    tool.clone_from(before);
                } else if tool.display == before.display {
                    tool.full.clone_from(&before.full);
                }
                if tool.shows_as(before) {
                    tool.revision = before.revision;
                }
            }
        }
        state.last_seq = state.last_seq.max(previous.last_seq);
        state.background_calls = std::mem::take(&mut previous.background_calls);
        state.voided_inputs = std::mem::take(&mut previous.voided_inputs);
        state.estimated_cost_usd = previous.estimated_cost_usd;
        for approval in &previous.approvals {
            if approval.escalated
                && !state
                    .approvals
                    .iter()
                    .any(|held| held.approval_id == approval.approval_id)
            {
                state.approvals.push(approval.clone());
            }
        }
        state.version = previous.version.max(state.version).wrapping_add(1);
        *previous = state;
        self.seed_settings(session_id);
    }
}

/// Puts back, by their times, those of `warnings` that no held event made,
/// such as a server that is unavailable or a connection that failed: the
/// user may not have read them yet.
fn keep_notices(state: &mut SessionState, warnings: Vec<(TranscriptItem, jiff::Timestamp)>) {
    let shown = state
        .transcript
        .iter()
        .filter_map(|item| match item {
            TranscriptItem::Event { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect::<HashSet<_>>();
    for (item, time) in warnings {
        let TranscriptItem::Event { id, text, .. } = &item else {
            continue;
        };
        // Its place is after the last row no newer than it; one older than
        // every row kept went with the runs dropped.
        let Some(before) = state.transcript.iter().rposition(|row| {
            !matches!(row, TranscriptItem::History { .. })
                && state.item_time(row.id()).is_some_and(|at| at <= time)
        }) else {
            continue;
        };
        if shown.contains(text) {
            continue;
        }
        state.next_transcript_id = state.next_transcript_id.max(*id);
        state.item_times.insert(*id, time);
        for message in state.producer_messages.values_mut() {
            if message.transcript_index > before {
                message.transcript_index += 1;
            }
        }
        state.transcript.insert(before + 1, item);
    }
}

/// Shows the state of a read on the matching cut result, updating its row.
fn show_cut_read(state: &mut SessionState, call_id: ToolCallId, seq: u64, read: CutState) {
    state.update_tool(call_id, |tool| {
        if let Some(cut) = &mut tool.cut
            && cut.seq == seq
        {
            cut.state = read;
        }
    });
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
