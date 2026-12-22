//! Disposable run bookmarks beside `view.json`. A delta names physical lines,
//! not copies of large setup events. A sequence that stays in the header keeps
//! pointing at its original line; refolding projects partial ACP updates anew.

use super::*;
use cookie_agent_protocol::{EventsView, HISTORY_FORMAT, display_view};
use std::collections::BTreeMap;
use std::io::{Seek as _, SeekFrom};

pub(crate) const FILE: &str = "page-bookmarks.jsonl";
const SPACING: u64 = 96 * 1024;
const MAX_RANGE: u64 = 4 * 1024 * 1024;
const MAX_INDEX: u64 = 4 * 1024 * 1024;
/// Raised when [`display_view::state_events`] picks a header differently,
/// which makes older marks wrong.
const VERSION: u32 = 1;

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Line {
    seq: u64,
    timestamp: Timestamp,
    start: u64,
    end: u64,
}

impl Line {
    fn matches(&self, event: &StoredEvent) -> bool {
        self.seq == event.seq && self.timestamp == event.timestamp
    }

    fn event(self, path: &Path, id: SessionId) -> Option<Arc<StoredEvent>> {
        if self.end.checked_sub(self.start)? > MAX_RANGE {
            return None;
        }
        let mut read = read_view_records(path, self.start, self.end).ok()??;
        let event = read.records.pop()?;
        (read.records.is_empty()
            && read.ends == [self.end]
            && self.matches(&event)
            && event.session_id == id)
            .then(|| Arc::new(event))
    }
}

#[derive(Serialize, Deserialize)]
struct Mark {
    #[serde(default)]
    version: u32,
    history_format: u32,
    session: SessionId,
    previous: u64,
    at: Line,
    remove: Vec<u64>,
    add: Vec<Line>,
}

/// Stop at the first incomplete or broken link. An interrupted append leaves
/// earlier marks usable and the next writer can discard just that suffix.
fn load(file: &Path, id: SessionId) -> Option<(Vec<Mark>, u64, u64)> {
    let size = match fs::symlink_metadata(file) {
        Ok(m) if m.is_file() && m.len() <= MAX_INDEX => m.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some((vec![], 0, 0)),
        _ => return None,
    };
    let bytes = fs::read(file).ok()?;
    if bytes.len() as u64 != size {
        return None;
    }
    let mut marks = Vec::new();
    let (mut seq, mut end, mut used) = (0, 0, 0);
    for line in bytes.split_inclusive(|&b| b == b'\n') {
        let Ok(mark) = serde_json::from_slice::<Mark>(line) else {
            break;
        };
        if !line.ends_with(b"\n")
            || mark.version != VERSION
            || mark.history_format != HISTORY_FORMAT
            || mark.session != id
            || mark.previous != seq
            || mark.at.seq <= seq
            || mark.at.start < end
            || mark.at.end <= mark.at.start
            || mark
                .add
                .iter()
                .any(|e| e.seq >= mark.at.seq || e.end > mark.at.start)
        {
            break;
        }
        seq = mark.at.seq;
        end = mark.at.end;
        used += line.len() as u64;
        marks.push(mark);
    }
    Some((marks, used, size))
}

fn refs(marks: &[Mark]) -> Option<BTreeMap<u64, Line>> {
    let mut held = BTreeMap::new();
    for mark in marks {
        for seq in &mark.remove {
            held.remove(seq)?;
        }
        for &line in &mark.add {
            if held.insert(line.seq, line).is_some() {
                return None;
            }
        }
    }
    Some(held)
}

impl EventLog {
    /// A checkpoint may have released individual offsets. Only look in its
    /// nearest sparse interval, not from the beginning of history.
    fn page_offset(&self, seq: u64) -> Option<u64> {
        if let Some(at) = self.line_start(seq) {
            return Some(at);
        }
        let lines = self.storage().lines.clone()?;
        let start = lines.start_at_or_before(seq);
        let end = lines.start_at_or_after(seq.checked_add(1)?);
        if end.saturating_sub(start) > MAX_RANGE {
            return None;
        }
        scan_line_starts(self.path(), start, end)
            .ok()?
            .into_iter()
            .find(|(s, _)| *s == seq)
            .map(|(_, offset)| offset)
    }

    /// Called when a run moves the view. Nothing in this cache is required
    /// for a write to succeed, and a read-only cold refresh must not append.
    pub(crate) fn note_page(
        &self,
        seq: u64,
        timestamp: Timestamp,
        start: u64,
        header: &[Arc<StoredEvent>],
        cuts: u64,
    ) -> Option<()> {
        if self.read_only || !self.diagnostics.is_empty() {
            return None;
        }
        let id = header.first()?.session_id;
        let file = self.path().with_file_name(FILE);
        let (marks, used, size) = load(&file, id)?;
        if let Some(last) = marks.last()
            && (seq <= last.at.seq || start.saturating_sub(last.at.start) < SPACING)
        {
            return None;
        }
        let mut old = refs(&marks)?;
        let mut add = vec![];
        for event in header {
            if old.remove(&event.seq).is_none() {
                add.push(Line {
                    seq: event.seq,
                    timestamp: event.timestamp,
                    start: self.page_offset(event.seq)?,
                    end: self.page_offset(event.seq.checked_add(1)?)?,
                });
            }
        }
        let mark = Mark {
            version: VERSION,
            history_format: HISTORY_FORMAT,
            session: id,
            previous: marks.last().map_or(0, |m| m.at.seq),
            at: Line {
                seq,
                timestamp,
                start,
                end: self.page_offset(seq.checked_add(1)?)?,
            },
            remove: old.into_keys().collect(),
            add,
        };
        let mut bytes = serde_json::to_vec(&mark).ok()?;
        bytes.push(b'\n');
        // Serialize with cuts and other writers of this log, after the fold.
        let _guard = self.append.lock().unwrap_or_else(|p| p.into_inner());
        if self.cut_count() != cuts || used + bytes.len() as u64 > MAX_INDEX {
            return None;
        }
        // Written at `used`, not appended: Windows refuses `set_len` on a
        // handle opened only to append, which would keep a torn tail.
        let mut options = OpenOptions::new();
        options.write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options
                .create(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW);
        }
        #[cfg(windows)]
        if !file.exists() {
            cookie_agent_models::secure_store::create_windows_private_file(&file).ok()?;
        }
        let mut writer = options.open(file).ok()?;
        let meta = writer.metadata().ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if meta.nlink() != 1 {
                return None;
            }
        }
        if meta.len() != size {
            return None;
        }
        if used != size {
            writer.set_len(used).ok()?;
        }
        writer.seek(SeekFrom::Start(used)).ok()?;
        writer.write_all(&bytes).ok()
    }
}

/// A single record needs no reconstructed page header. Start at the
/// nearest marked run, or at creation before the first mark. Never answer
/// absence from this cache: skipped or missing lines belong to the loader.
pub(crate) fn event(path: &Path, id: SessionId, seq: u64) -> Option<Arc<StoredEvent>> {
    let (marks, _, _) = load(&path.with_file_name(FILE), id)?;
    marks.first()?;
    let at = marks.iter().rev().find(|m| m.at.seq <= seq).map(|m| m.at);
    let (start, first) = at.map_or((0, 1), |line| (line.start, line.seq));
    let count = seq.checked_sub(first)?.checked_add(1)?;
    let mut read =
        read_view_lines(path, start, start.checked_add(MAX_RANGE)?, Some(count)).ok()??;
    if read.creation.session_id != id
        || !matches!(
            read.creation.payload,
            EventPayload::SessionCreated {
                history_format: HISTORY_FORMAT,
                ..
            }
        )
        || read.records.len() as u64 != count
        || read
            .records
            .iter()
            .enumerate()
            .any(|(i, e)| e.session_id != id || e.seq != first + i as u64)
    {
        return None;
    }
    let boundary = read.records.first()?;
    if let Some(line) = at {
        if !line.matches(boundary)
            || read.ends.first()? != &line.end
            || !matches!(
                boundary.payload,
                EventPayload::RunStarted { .. } | EventPayload::UserInputSubmitted { .. }
            )
        {
            return None;
        }
    } else if boundary != &read.creation {
        return None;
    }
    read.records.pop().map(Arc::new)
}

/// `cursor` is the exact end line when the stamped tail knows it. Farther
/// back, stop at the next persisted boundary and verify both ends. Physical
/// bytes are just a hint: double the interval if the display still fits.
pub(crate) fn older(
    path: &Path,
    id: SessionId,
    before: u64,
    cursor: (u64, u64, Timestamp),
    view: EventsView,
    budget: usize,
    delta: bool,
) -> Option<OlderPage> {
    let (marks, _, _) = load(&path.with_file_name(FILE), id)?;
    let split = marks.partition_point(|m| m.at.seq < before);
    let upper = marks.get(split).map(|m| m.at);
    let (end, stop, time) = upper.map_or(cursor, |at| (at.end, at.seq, at.timestamp));
    marks.first()?;
    let mut span = (budget as u64).max(1);
    if span > MAX_RANGE || before > stop {
        return None;
    }
    // Discount lines beyond the cursor when estimating how far back to seek.
    if let Some(prev) = marks[..split].last() {
        let over = end
            .checked_sub(prev.at.start)?
            .saturating_mul(stop - before)
            / (stop - prev.at.seq);
        span = span.saturating_add(over);
    }
    loop {
        let n = marks[..split].partition_point(|m| m.at.start <= end.saturating_sub(span));
        let at = marks[..n].last().map(|m| m.at);
        let offset = at.map_or(0, |p| p.start);
        if end.checked_sub(offset)? > MAX_RANGE {
            return None;
        }
        let read = read_view_records(path, offset, end).ok()??;
        let first = read.records.first()?;
        let last = read.records.last()?;
        if read.creation.session_id != id
            || !matches!(
                read.creation.payload,
                EventPayload::SessionCreated {
                    history_format: HISTORY_FORMAT,
                    ..
                }
            )
            || read.ends.last() != Some(&end)
            || last.seq != stop
            || last.timestamp != time
            || upper.is_some_and(|at| read.ends.iter().rev().nth(1) != Some(&at.start))
            || ((upper.is_some() || stop != before)
                && !matches!(
                    last.payload,
                    EventPayload::RunStarted { .. } | EventPayload::UserInputSubmitted { .. }
                ))
            || first.seq >= before
            || read
                .records
                .iter()
                .enumerate()
                .any(|(i, e)| e.session_id != id || first.seq.checked_add(i as u64) != Some(e.seq))
        {
            return None;
        }
        let mut reader = if let Some(at) = at {
            if !at.matches(first)
                || read.ends.first() != Some(&at.end)
                || !matches!(
                    first.payload,
                    EventPayload::RunStarted { .. } | EventPayload::UserInputSubmitted { .. }
                )
            {
                return None;
            }
            let held = refs(&marks[..n])?;
            held.values().try_fold(MAX_RANGE, |left, line| {
                left.checked_sub(line.end.checked_sub(line.start)?)
            })?;
            let events = held
                .into_values()
                .map(|e| e.event(path, id))
                .collect::<Option<Vec<_>>>()?;
            if events.first()?.as_ref() != &read.creation {
                return None;
            }
            display_view::OlderPageReader::after_prefix(
                view,
                budget,
                display_view::state_events(&events),
            )
        } else {
            display_view::OlderPageReader::new(view, budget)
        };
        for e in read.records.into_iter().take_while(|e| e.seq < before) {
            reader.observe(Arc::new(e));
        }
        if n == 0 || reader.suffix_is_sufficient() {
            return Some(OlderPage {
                header_at_end: delta.then(|| reader.header_at_end()),
                window: reader.finish(),
            });
        }
        span = (end - offset).saturating_mul(2);
    }
}
