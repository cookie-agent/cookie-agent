//! `view.json`: a session's newest-first view, cached
//! (`docs/site/specs/session-storage-v3.md` section 4.1).
//!
//! A cold open answers `event.subscribe` with `from: "tail"` from the cache
//! instead of parsing the whole log: the cache names a run boundary of the
//! log, where its line starts in the file, and the header of everything
//! before it ([`display_view::state_events`]). The reader parses the log
//! from that line to its end and cuts the window from those events
//! ([`display_view::tail_window_after`]); the header composes with them, so
//! the answer is the one the whole log gives. The boundary is chosen so that
//! every window up to [`VIEW_BUDGET`] starts after it, and stays so as the
//! log grows.
//!
//! The file is a cache: it is written without a sync, a missing, unreadable,
//! or stale one means parsing the log, and it is checked against the log
//! before it is used (the line at its offset must be the record it names,
//! whole, which a revert or a rewritten log no longer has there).

use cookie_agent_protocol::{EventsView, display_view};

use super::*;
use crate::events::state_file::{STATE_FILE, StateFile};
use crate::events::{OlderPage, VIEW_BUDGET};

/// The cache's file in a session's directory.
pub const VIEW_FILE: &str = "view.json";
/// The version of [`VIEW_FILE`]'s shape this build reads and writes, raised
/// too when [`display_view::state_events`] picks a header differently (2:
/// the latest `system_prompt_composed`, whatever run wrote it).
const VIEW_VERSION: u32 = 2;
#[derive(serde::Deserialize, serde::Serialize)]
struct ViewCache {
    version: u32,
    /// The history format of the log the cache was cut from.
    history_format: u32,
    start: ViewStart,
    /// [`display_view::state_events`] of the log's events before `start`.
    header: Vec<Arc<StoredEvent>>,
}

/// The run boundary the cache reads the log from.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub(super) struct ViewStart {
    seq: u64,
    timestamp: jiff::Timestamp,
    /// Where its line starts in `events.jsonl`.
    offset: u64,
}

/// What a cache gives a reader: the header before the boundary, and the
/// log's events from the boundary to its end.
pub(super) struct CachedView {
    pub(super) header: Vec<Arc<StoredEvent>>,
    pub(super) events: Vec<Arc<StoredEvent>>,
    index: Option<TailIndex>,
}

/// A cold tail validated the run boundary and read to the end of this
/// particular file generation. Keep only its settled prefix header and
/// positions. `view.json` alone cannot vouch for a later page: it doesn't
/// record the file identity, or even how long the log was when written.
#[derive(Debug)]
pub(super) struct TailIndex {
    pub(super) created: Instant,
    id: SessionId,
    stamp: FileStamp,
    start: ViewStart,
    header: Vec<Arc<StoredEvent>>,
    // Contiguous from `start.seq`.
    lines: Vec<TailLine>,
    // Closer run boundaries in that same tail and their settled headers.
    marks: Vec<(usize, Vec<Arc<StoredEvent>>)>,
}

#[derive(Debug)]
struct TailLine {
    end: u64,
    timestamp: jiff::Timestamp,
    display_before: usize,
}

impl TailIndex {
    // A view can include an unbounded unfinished run. Don't keep an index
    // proportional to that run, or a header larger than a page bookmark.
    const MAX_LINES: usize = 8192;
    const MAX_CACHE_BYTES: usize = 1024 * 1024;

    fn new(cache: &ViewCache, read: &crate::events::ViewRecords, stamp: FileStamp) -> Option<Self> {
        let id = read.creation.session_id;
        let start = cache.start;
        // Format 8 and later store their records alike.
        if !(cookie_agent_protocol::LEAN_HISTORY_FORMAT..=cookie_agent_protocol::HISTORY_FORMAT)
            .contains(&cache.history_format)
            || !crate::events::is_lean_creation(&read.creation.payload)
            || cache.header.first()?.as_ref() != &read.creation
            || cache
                .header
                .iter()
                .any(|event| event.session_id != id || event.seq >= start.seq)
            || display_view::state_events(&cache.header) != cache.header
        {
            return None;
        }
        let first = read.records.first()?;
        if first.seq != start.seq
            || first.timestamp != start.timestamp
            || !matches!(
                first.payload,
                EventPayload::RunStarted { .. } | EventPayload::UserInputSubmitted { .. }
            )
            || read.ends.last()? != &stamp.length
            || read.records.len() > Self::MAX_LINES
            || read.records.iter().enumerate().any(|(i, record)| {
                record.session_id != id || start.seq.checked_add(i as u64) != Some(record.seq)
            })
        {
            return None;
        }
        Some(Self {
            created: Instant::now(),
            id,
            stamp,
            start,
            header: cache.header.clone(),
            marks: Vec::new(),
            lines: read
                .ends
                .iter()
                .zip(&read.records)
                .map(|(&end, event)| TailLine {
                    end,
                    timestamp: event.timestamp,
                    display_before: 0,
                })
                .collect(),
        })
    }

    /// While the decoded tail is available, note closer starting points for
    /// older pages. A display budget can skip many lines, so count what the
    /// page reader counts, not the size of the file.
    fn note_runs(&mut self, events: &[Arc<StoredEvent>]) {
        let mut fold = display_view::StateEventsFold::default();
        for event in &self.header {
            fold.observe(event);
        }
        let mut left = Self::MAX_CACHE_BYTES;
        let mut total = 0usize;
        let mut last = 0;
        for (i, event) in events.iter().enumerate() {
            self.lines[i].display_before = total;
            if i - last >= 64
                && matches!(
                    event.payload,
                    EventPayload::RunStarted { .. } | EventPayload::UserInputSubmitted { .. }
                )
            {
                let header = fold.checkpoint();
                let Some(bytes) =
                    crate::events::bookmark_bytes(&header).filter(|bytes| *bytes <= left)
                else {
                    break;
                };
                self.marks.push((i, header));
                left -= bytes;
                last = i;
            }
            total = total.saturating_add(display_view::budget_size(event, EventsView::Display));
            fold.observe(event);
        }
    }

    /// Reproduce a view bookmark in memory with a smaller budget for short
    /// fixtures. No cache file is needed or written in their directories.
    #[cfg(test)]
    pub(super) fn for_test(path: &Path, full: &EventLog) -> Option<Self> {
        let events = full.event_snapshot();
        let start = display_view::cache_start(&events, 64 * 1024)?;
        let first = &events[start];
        let offset = full.line_start(first.seq)?;
        let cache = ViewCache {
            version: VIEW_VERSION,
            history_format: cookie_agent_protocol::HISTORY_FORMAT,
            start: ViewStart {
                seq: first.seq,
                timestamp: first.timestamp,
                offset,
            },
            header: display_view::state_events(&events[..start]),
        };
        let read = crate::events::read_view_records(path, offset, u64::MAX).ok()??;
        let mut index = TailIndex::new(&cache, &read, log_stamp(path).ok()??)?;
        index.note_runs(&events[start..]);
        Some(index)
    }

    fn event(&self, path: &Path, seq: u64) -> Option<Arc<StoredEvent>> {
        let i = usize::try_from(seq.checked_sub(self.start.seq)?).ok()?;
        let line = self.lines.get(i)?;
        let offset = if i == 0 {
            self.start.offset
        } else {
            self.lines[i - 1].end
        };
        let mut read = crate::events::read_view_records(path, offset, line.end).ok()??;
        let event = read.records.pop()?;
        (read.ends == [line.end]
            && self.header.first()?.as_ref() == &read.creation
            && event.session_id == self.id
            && event.seq == seq
            && event.timestamp == line.timestamp)
            .then(|| Arc::new(event))
    }

    pub(super) fn page(
        &self,
        path: &Path,
        before: u64,
        view: EventsView,
        budget: usize,
        delta: bool,
    ) -> Option<OlderPage> {
        let count = usize::try_from(before.saturating_sub(self.start.seq)).ok()?;
        let line = self.lines.get(count)?;
        if log_stamp(path).ok()?? != self.stamp {
            return None;
        }
        if count < 2 || line.display_before <= budget {
            let cursor = (line.end, before.max(self.start.seq), line.timestamp);
            let page = crate::events::page_file::older(
                path, self.id, before, cursor, view, budget, delta,
            )?;
            return (log_stamp(path).ok()?? == self.stamp).then_some(page);
        }
        let (start, offset, header) = self
            .marks
            .iter()
            .rev()
            .find(|(i, _)| {
                *i <= count - 2
                    && line
                        .display_before
                        .saturating_sub(self.lines[*i].display_before)
                        > budget
            })
            .map_or((0, self.start.offset, &self.header), |(i, header)| {
                (*i, self.lines[*i - 1].end, header)
            });
        // Include the client's boundary line in the read, not in the page.
        let mut read = crate::events::read_view_records(path, offset, line.end).ok()??;
        let boundary = read.records.pop()?;
        let first = read.records.first()?;
        if read.records.len() != count - start
            || header.first()?.as_ref() != &read.creation
            || first.seq != self.start.seq + start as u64
            || first.timestamp != self.lines[start].timestamp
            || boundary.seq != before
            || boundary.timestamp != line.timestamp
            || read.ends.last()? != &line.end
        {
            return None;
        }
        let mut reader = display_view::OlderPageReader::after_prefix(view, budget, header.clone());
        for event in read.records {
            reader.observe(Arc::new(event));
        }
        if !reader.suffix_is_sufficient() {
            return None;
        }
        let page = OlderPage {
            header_at_end: delta.then(|| reader.header_at_end()),
            window: reader.finish(),
        };
        (log_stamp(path).ok()?? == self.stamp).then_some(page)
    }
}

/// The cache of the session in `dir`, whose log is `events_path`, with the
/// log read from its boundary on; `None` when there is none, or it does not
/// match the log.
pub(super) fn read_view(dir: &Path, events_path: &Path) -> Option<CachedView> {
    let stamp = log_stamp(events_path).ok().flatten();
    let bytes = cookie_agent_models::secure_store::read_replaced(&dir.join(VIEW_FILE)).ok()?;
    let cache = cookie_agent_protocol::read_stored_history(|| {
        serde_json::from_slice::<ViewCache>(&bytes).ok()
    })?;
    if cache.version != VIEW_VERSION
        || !cookie_agent_protocol::is_current_history_format(cache.history_format)
    {
        return None;
    }
    let read =
        crate::events::read_view_records(events_path, cache.start.offset, u64::MAX).ok()??;
    let first = read.records.first()?;
    if first.seq != cache.start.seq || first.timestamp != cache.start.timestamp {
        return None;
    }
    let index = stamp
        .filter(|stamp| {
            bytes.len() <= TailIndex::MAX_CACHE_BYTES
                && log_stamp(events_path).ok().flatten().as_ref() == Some(stamp)
        })
        .and_then(|stamp| TailIndex::new(&cache, &read, stamp));
    Some(CachedView {
        index,
        header: cache.header,
        events: read.records.into_iter().map(Arc::new).collect(),
    })
}

/// Writes the cache of `log`, a session's whole persisted log, unless the
/// cache would start where `written` says the last one did. Returns where it
/// starts, or `None` when the log has no cache: it fits a window whole, its
/// file's layout is not known, or its load skipped or repaired a record
/// after the boundary, which the reader would not read as the loader did.
///
/// A log that holds its events walks back from their end to find where. A
/// windowed one kept up with that as it grew, so this reads none of its log.
pub(super) fn write_view(
    log: &EventLog,
    written: Option<ViewStart>,
) -> Result<Option<ViewStart>, SessionError> {
    if !log.is_persisted() || log.is_render_only() || log.is_converted() {
        return Ok(None);
    }
    let cuts = log.cut_count();
    let fold = log.view_start_fold();
    let (seq, timestamp, mut header) = match &fold {
        Some(fold) => {
            let Some(start) = fold.start() else {
                return Ok(None);
            };
            (start.seq, start.timestamp, None)
        }
        None => {
            let Some((first, header)) = log.history()?.view_cache_start(VIEW_BUDGET)? else {
                return Ok(None);
            };
            (first.seq, first.timestamp, Some(header))
        }
    };
    if log
        .diagnostics()
        .iter()
        .any(|diagnostic| diagnostic.seq >= seq)
    {
        return Ok(None);
    }
    let Some(offset) = log.line_start(seq) else {
        return Ok(None);
    };
    let view_start = ViewStart {
        seq,
        timestamp,
        offset,
    };
    if written == Some(view_start) {
        return Ok(Some(view_start));
    }
    let header = header
        .take()
        .or_else(|| fold.as_ref().map(|fold| fold.header().to_vec()))
        .unwrap_or_default();
    let cache = ViewCache {
        version: VIEW_VERSION,
        history_format: cookie_agent_protocol::HISTORY_FORMAT,
        start: view_start,
        header,
    };
    let Some(dir) = log.path().parent() else {
        return Ok(None);
    };
    let path = dir.join(VIEW_FILE);
    let bytes = serde_json::to_vec(&cache).map_err(|source| SessionError::Json {
        path: path.clone(),
        source,
    })?;
    replace_cache_file(&path, &bytes, CacheSync::Atomic)?;
    let _ = log.note_page(seq, timestamp, offset, &cache.header, cuts);
    Ok(Some(view_start))
}

/// Replaces the `state.json` beside `log` with `state`, a temporary renamed over
/// the old one and never synced: a crash loses nothing but the time to fold.
pub(super) fn write_state(log: &EventLog, state: &StateFile) -> Result<(), SessionError> {
    let Some(dir) = log.path().parent() else {
        return Ok(());
    };
    let path = dir.join(STATE_FILE);
    let bytes = state.to_bytes().map_err(|source| SessionError::Json {
        path: path.clone(),
        source,
    })?;
    replace_cache_file(&path, &bytes, CacheSync::Atomic)
}

/// Writes `state`, which `log` gave when its cut count was `cuts`, and notes it
/// written, unless a revert cut the log since. A revert removes the file and
/// notes nothing written; a write in flight would put back the file from before
/// the cut, which no longer matches, and note the log written as far as it then
/// was, holding later writes off until the log grew past that again. A revert
/// between the check and the rename leaves such a file, still noting nothing.
pub(super) fn write_state_unless_cut(
    log: &EventLog,
    state: &StateFile,
    cuts: u64,
) -> Result<(), SessionError> {
    if log.cut_count() != cuts {
        return Ok(());
    }
    write_state(log, state)?;
    if log.cut_count() == cuts {
        log.note_state_written(state);
    }
    Ok(())
}

/// The answer to `event.subscribe` with `from: "tail"` for `window`.
pub(super) fn newest_first(window: display_view::Window) -> EventsSubscribeResult {
    EventsSubscribeResult {
        events: window.events,
        has_more: false,
        stale_cursor: false,
        window: Some(cookie_agent_protocol::HistoryWindow {
            header: window.header,
            older_cursor: window.older_cursor,
            gap: window.gap,
        }),
        cut: window.cut,
        spans: Vec::new(),
        live: false,
        view_events: None,
    }
}

impl SessionStore {
    /// Writes `id`'s `state.json` from its resident log when `due` says so of how
    /// much of the log came since the last write (`docs/site/specs/forever-sessions.md`
    /// section 4.2). Only the owner writes it, a log that should have none is left
    /// alone, and appends are held off only while what it holds is copied: the
    /// file is written outside every lock. A failure is only logged: the file is
    /// not needed. The log's artifact owner journal is compacted then too, under
    /// the session's slot as an append writes it.
    pub(super) fn refresh_state(&self, id: SessionId, due: impl FnOnce(&EventLog) -> bool) {
        if !self.is_owned(id) {
            return;
        }
        let Some(resident) = self.get_resident(id) else {
            return;
        };
        if !due(&resident.log) {
            return;
        }
        let log = Arc::clone(&resident.log);
        drop(resident);
        crate::blocking::off_worker(|| {
            // The cut count before the state: a revert in between leaves the
            // state of what stays, and the write out for nothing.
            let (state, cuts) = {
                let _slot = self.lock_session(id);
                let cuts = log.cut_count();
                let state = self
                    .get_resident(id)
                    .filter(|session| Arc::ptr_eq(&session.log, &log))
                    .and_then(|session| log.state_file(&session));
                if state.is_some()
                    && self.is_owned(id)
                    && let Err(error) = log.compact_artifact_owners()
                {
                    eprintln!("session {id}: its artifact owners were not compacted: {error}");
                }
                (state, cuts)
            };
            let Some(state) = state else {
                return;
            };
            #[cfg(any(test, feature = "test-support"))]
            {
                let hook = self
                    .state_write_hook
                    .0
                    .lock()
                    .expect("hook lock poisoned")
                    .take();
                if let Some(hook) = hook {
                    hook(id);
                }
            }
            if let Err(error) = write_state_unless_cut(&log, &state, cuts) {
                eprintln!("session {id}: state.json was not written: {error}");
            }
        });
    }

    /// Writes `id`'s `state.json` from `log`, a read-only parse of its file,
    /// when `id` is not in memory and no other process holds its tree, so nothing
    /// appends to the file: the parse then holds what an owned log would. A
    /// session that is only read otherwise folds its whole log at every cold
    /// open until it leaves memory owned, as every session does once after a
    /// `STATE_VERSION` change. It takes no store lock, as a read can run under
    /// any of them, and does not keep the tree's, which would turn away a process
    /// taking the tree over. One that does so after the check may append, which
    /// leaves a file of fewer records, or revert, which leaves one that does not
    /// match, as [`write_state_unless_cut`] can.
    pub(super) fn save_read_only_state(&self, id: SessionId, log: &Arc<EventLog>) {
        let root = self.parent_root_of(id).unwrap_or(id);
        if self.is_resident(id)
            || !(self.holds_tree(root)
                || crate::ownership::is_unheld(&self.tree_root_dir(root)).unwrap_or(false))
        {
            return;
        }
        // A fold that could not keep the projection as it opened the log
        // (`Observed::NeedsRefold`) leaves a pass of it whole, once.
        let Some(state) = log.read_only_state_file(|| {
            projection(Arc::clone(log))
                .ok()
                .map(|session| session.folds)
        }) else {
            return;
        };
        crate::blocking::off_worker(|| match write_state(log, &state) {
            Ok(()) => log.note_state_written(&state),
            Err(error) => eprintln!("session {id}: state.json was not written: {error}"),
        });
    }

    /// Brings `id`'s view cache up to `log`, its whole log, when the cache
    /// would start elsewhere than the last one this process wrote. A failure
    /// is only logged: the cache is not needed.
    pub(super) fn refresh_view(&self, id: SessionId, log: &EventLog) {
        let written = self
            .views
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&id)
            .copied();
        match write_view(log, written) {
            Ok(Some(start)) => {
                self.views
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(id, start);
            }
            Ok(None) => {}
            Err(error) => eprintln!("session {id}: the view cache was not written: {error}"),
        }
    }

    /// Writes `id`'s view cache from its resident log, if it is resident.
    pub fn refresh_resident_view(&self, id: SessionId) {
        if let Some(resident) = self.get_resident(id) {
            self.refresh_view(id, &resident.log);
        }
    }

    /// The newest-first answer for `id` (`event.subscribe` with `from:
    /// "tail"`) with `owner`'s live tail registered where its events end.
    ///
    /// Neither `id`'s tree is completed nor `id` opened: a resident session
    /// is answered from memory, any other from its view cache or its parsed
    /// log. The handoff to the tail is exact as the final page's is: the
    /// tail is registered under the session's slot, which every append
    /// takes, after checking that what was read is still the whole log —
    /// the same resident log, or for a session not resident, whose log only
    /// grows through a resident one, a file unchanged since it was read.
    pub fn subscribe_tail(
        &self,
        id: SessionId,
        view: EventsView,
        budget: usize,
        owner: Option<TailOwner>,
    ) -> Result<
        (
            EventsSubscribeResult,
            mpsc::Receiver<EventSubscriptionMessage>,
        ),
        SessionError,
    > {
        let (answer, receiver) = self.newest_first(id, view, budget, Some(owner))?;
        Ok((answer, receiver.expect("a live answer registers its tail")))
    }

    /// [`Self::subscribe_tail`] without a live tail, for a session this
    /// process does not own.
    pub fn snapshot_tail(
        &self,
        id: SessionId,
        view: EventsView,
        budget: usize,
    ) -> Result<EventsSubscribeResult, SessionError> {
        Ok(self.newest_first(id, view, budget, None)?.0)
    }

    #[allow(clippy::type_complexity)]
    fn newest_first(
        &self,
        id: SessionId,
        view: EventsView,
        budget: usize,
        tail: Option<Option<TailOwner>>,
    ) -> Result<
        (
            EventsSubscribeResult,
            Option<mpsc::Receiver<EventSubscriptionMessage>>,
        ),
        SessionError,
    > {
        /// Reads that may lose the race with an append before one is done
        /// holding the session's slot throughout.
        const UNLOCKED_ATTEMPTS: usize = 3;
        for attempt in 0..=UNLOCKED_ATTEMPTS {
            let locked = attempt == UNLOCKED_ATTEMPTS && tail.is_some();
            let held = locked.then(|| self.lock_session(id));
            if self.get_resident(id).is_none() {
                let session_dir = self.resolve_dir(id)?;
                if !session_dir.is_dir() {
                    return Err(SessionError::Missing(id));
                }
                let path = session_dir.join(EVENTS_FILE);
                let fingerprint = ReadOnlyLogFingerprint::of(&path)?;
                let (window, tip) = self.cold_window(id, &session_dir, &path, view, budget)?;
                let Some(owner) = tail else {
                    return Ok((newest_first(window), None));
                };
                let _slot = held.unwrap_or_else(|| self.lock_session(id));
                self.ensure_open()?;
                // Under the slot throughout, nothing can have moved.
                if locked
                    || (self.get_resident(id).is_none()
                        && ReadOnlyLogFingerprint::of(&path)? == fingerprint)
                {
                    let receiver = self.register_tail(id, tip, owner, true);
                    return Ok((newest_first(window), Some(receiver)));
                }
                // Appended, or made resident, since it was read.
                continue;
            }
            let (events, receiver) = {
                let _slot = held.unwrap_or_else(|| self.lock_session(id));
                self.ensure_open()?;
                let Some(resident) = self.get_resident(id) else {
                    continue;
                };
                // Records still waiting for a sync are in it: their
                // publication skips the tail. The slot holds appends off, so
                // the pass ends where the tail starts, and it is read outside
                // the slot.
                let events = resident.log.newest_pass()?;
                let receiver = tail.map(|owner| {
                    let tip = resident.log.last_event().map_or(0, |event| event.seq);
                    self.register_tail(id, tip, owner, true)
                });
                (events, receiver)
            };
            return Ok((newest_first(events.tail_window(view, budget)?), receiver));
        }
        Err(SessionError::TreeContended(id))
    }

    /// Try an older page within a recent, verified cold tail. A miss, including
    /// any read error, leaves the normal log open to validate and diagnose it.
    pub fn page_from_tail(
        &self,
        id: SessionId,
        before: u64,
        view: EventsView,
        budget: usize,
        delta: bool,
    ) -> Option<OlderPage> {
        let index = self.tail_index(id)?;
        let path = self.cold_path(id)?;
        index.page(&path, before, view, budget, delta)
    }

    /// A whole event for `event.read`. Unlike a page, even before a cold
    /// tail we can verify the requested line without knowing prefix state.
    pub fn event_from_bookmark(&self, id: SessionId, seq: u64) -> Option<Arc<StoredEvent>> {
        let path = self.cold_path(id)?;
        let stamp = log_stamp(&path).ok()??;
        let index = self.tail_index(id);
        if index.as_ref().is_some_and(|index| index.stamp != stamp) {
            return None;
        }
        let event = match index {
            Some(index) if seq >= index.start.seq => index.event(&path, seq)?,
            _ => crate::events::page_file::event(&path, id, seq)?,
        };
        (log_stamp(&path).ok()?? == stamp).then_some(event)
    }

    fn tail_index(&self, id: SessionId) -> Option<Arc<TailIndex>> {
        self.page_indexes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find(|index| index.id == id)
            .cloned()
    }

    fn cold_path(&self, id: SessionId) -> Option<PathBuf> {
        if self.get_resident(id).is_some()
            || self
                .read_only_logs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0
                .iter()
                .any(|entry| entry.id == id)
        {
            return None;
        }
        Some(self.resolve_dir(id).ok()?.join(EVENTS_FILE))
    }

    /// The newest-first window of `id`, a session not resident whose log is
    /// `path`, from its view cache when that answers, else from the parsed
    /// log; with the sequence of the last event read.
    fn cold_window(
        &self,
        id: SessionId,
        session_dir: &Path,
        path: &Path,
        view: EventsView,
        budget: usize,
    ) -> Result<(display_view::Window, u64), SessionError> {
        if let Some(cached) = read_view(session_dir, path)
            && let Some(window) =
                display_view::tail_window_after(&cached.header, &cached.events, view, budget)
        {
            if let Some(mut index) = cached.index
                && index.id == id
            {
                index.note_runs(&cached.events);
                let mut indexes = self
                    .page_indexes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                indexes.retain(|index| index.id != id);
                indexes.push_front(Arc::new(index));
                indexes.truncate(READ_ONLY_LOG_CACHE_ENTRIES);
            }
            let tip = cached.events.last().map_or(0, |event| event.seq);
            return Ok((window, tip));
        }
        let log = self.read_only_log(id, path.to_owned())?;
        // The parse is done; a session this process owns keeps what it
        // gives the next cold open, whatever this process last wrote, since
        // the cache did not answer.
        if self.is_owned(id) {
            self.views
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&id);
            self.refresh_view(id, &log);
        }
        let tip = log.last_event().map_or(0, |event| event.seq);
        Ok((log.newest_pass()?.tail_window(view, budget)?, tip))
    }
}
