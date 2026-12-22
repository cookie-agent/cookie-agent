//! Sparse seeks for older pages. A byte offset alone cannot answer a page:
//! its header folds the whole preceding log, and its display budget need not
//! count everything on disk. Keep bounded, settled header bookmarks in the
//! log's existing state snapshot; the page reader proves a seek is sufficient.

use std::{io, sync::Arc};

use cookie_agent_protocol::{
    StoredEvent,
    display_view::{CacheBoundary, StateEventsFold},
};
use serde::{Deserialize, Serialize};

use super::LineIndex;

const FIRST_SPACING: u64 = 512 * 1024;
const MAX_MARKS: usize = 32;
const MAX_HEADER_BYTES: usize = 1024 * 1024;

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Bookmark {
    pub(super) at: CacheBoundary,
    pub(super) offset: u64,
    pub(super) header: Vec<Arc<StoredEvent>>,
    bytes: usize,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(super) struct PageBookmarks {
    pub(super) marks: Arc<Vec<Arc<Bookmark>>>,
    pub(super) prefix: StateEventsFold,
    spacing: u64,
    last_attempt: u64,
}

impl PageBookmarks {
    /// Builds bookmarks when a previously buffered or whole log has all its
    /// records and their line positions already available.
    pub(super) fn of(events: &[Arc<StoredEvent>], lines: &LineIndex) -> Self {
        let mut bookmarks = Self::default();
        let mut starts = lines.starts.iter().peekable();
        for event in events {
            while starts.peek().is_some_and(|(seq, _)| *seq < event.seq) {
                starts.next();
            }
            let offset = starts
                .peek()
                .and_then(|(seq, offset)| (*seq == event.seq).then_some(*offset));
            bookmarks.observe(event, offset);
        }
        bookmarks
    }

    pub(super) fn observe(&mut self, event: &Arc<StoredEvent>, offset: Option<u64>) {
        if let Some(offset) = offset
            && offset.saturating_sub(self.last_attempt) >= self.spacing.max(FIRST_SPACING)
        {
            self.last_attempt = offset;
            let header = self.prefix.checkpoint();
            if let Some(bytes) = bookmark_bytes(&header) {
                let marks = Arc::make_mut(&mut self.marks);
                marks.push(Arc::new(Bookmark {
                    at: CacheBoundary {
                        seq: event.seq,
                        timestamp: event.timestamp,
                    },
                    offset,
                    header,
                    bytes,
                }));
                while marks.len() > MAX_MARKS
                    || marks.iter().map(|mark| mark.bytes).sum::<usize>() > MAX_HEADER_BYTES
                {
                    // Keep every other mark, starting at the newest, so a
                    // growing log keeps coverage without growing the snapshot.
                    let mut remaining = marks.len();
                    marks.retain(|_| {
                        remaining -= 1;
                        remaining.is_multiple_of(2)
                    });
                    self.spacing = self.spacing.max(FIRST_SPACING).saturating_mul(2);
                }
            }
        }
        self.prefix.observe(event);
    }

    /// Reject an out-of-range or unordered index before trusting seek offsets
    /// read from a state file. The page also checks the record it seeks to.
    pub(super) fn valid_at(&self, tip_seq: u64, tip_offset: u64) -> bool {
        let mut previous = (0, 0);
        let mut bytes_left = MAX_HEADER_BYTES;
        self.marks.len() <= MAX_MARKS
            && self.last_attempt <= tip_offset
            && self.marks.iter().all(|mark| {
                if mark.at.seq <= previous.0
                    || mark.at.seq > tip_seq
                    || mark.offset <= previous.1
                    || mark.offset > self.last_attempt
                    || mark.bytes > bytes_left
                {
                    return false;
                }
                previous = (mark.at.seq, mark.offset);
                bytes_left -= mark.bytes;
                true
            })
    }

    /// A revert has already folded the surviving prefix. Retain only offsets
    /// into it: a sequence beyond the cut can name a different record next.
    pub(super) fn truncate(&mut self, through_seq: u64, prefix: StateEventsFold) {
        Arc::make_mut(&mut self.marks).retain(|mark| mark.at.seq <= through_seq);
        self.last_attempt = self.marks.last().map_or(0, |mark| mark.offset);
        self.prefix = prefix;
    }
}

pub(crate) fn bookmark_bytes(header: &[Arc<StoredEvent>]) -> Option<usize> {
    let mut count = HeaderBytes::default();
    serde_json::to_writer(&mut count, header).ok()?;
    Some(count.0)
}

/// Counts the durable size without building a JSON buffer. An exceptionally
/// large header is not a bookmark; the page can read from an earlier one.
#[derive(Default)]
struct HeaderBytes(usize);

impl io::Write for HeaderBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_HEADER_BYTES - self.0 {
            return Err(io::Error::other(
                "older-page bookmark exceeds its byte limit",
            ));
        }
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
