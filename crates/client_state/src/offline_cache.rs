//! What a browser keeps of recent sessions between page loads
//! (`docs/site/specs/offline-web-app.md` section 4): the decisions, not the
//! storage. A [`Recorder`] watches the deliveries of a connection and builds
//! each session's [`CachedSession`] (its newest window and every stored
//! event after it); the client writes them out and, on a later launch, folds
//! one back into a [`StateStore`](crate::StateStore) with
//! [`CachedSession::deliveries`] as a tail answer it already knows how to
//! fold. The limits, which copies go first, and whether a copy still belongs
//! to the daemon at an address are decided here too.

use std::collections::{HashMap, HashSet};

use cookie_agent_protocol::{CutOutput, HistoryGap, SessionId, StoredEvent};
use cookie_agent_protocol_transport::{ClientDelivery, ReplayHistory, ReplayWindow};
use serde::{Deserialize, Serialize};

use crate::subscriptions::RECENT_SUBSCRIBED_TREES;

/// The most a session's copy may weigh as JSON: one over it is dropped, not
/// trimmed (a trim from the old end would leave its `header` wrong), and
/// opens from a fresh tail read next time.
pub const SESSION_LIMIT_BYTES: u64 = 2 << 20;

/// The most one daemon's copies may weigh together.
pub const DAEMON_LIMIT_BYTES: u64 = 32 << 20;

/// The layout of [`CachedSession`]'s JSON; a copy of another is dropped.
const LAYOUT: u32 = 1;

/// One session's copy: what the daemon answered when the session opened as
/// a tail (`window`, `events`, `cut`), and the stored events that came
/// after, as the protocol sends them. The answer's `spans` are not kept:
/// the client folds them back into the events before it delivers them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CachedSession {
    #[serde(default)]
    layout: u32,
    /// The settings events before the window the session's state depends on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header: Vec<StoredEvent>,
    /// Where older history starts; `None` when the window opens the log.
    #[serde(default)]
    pub older_cursor: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gap: Option<HistoryGap>,
    pub events: Vec<StoredEvent>,
    /// The tool results among `events` the display view cut.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cut: Vec<CutOutput>,
    /// The cursor to read on from: the newest event kept.
    pub last_seq: u64,
    /// When that event was written: with `last_seq`, how the daemon learns a
    /// revert replaced it.
    #[serde(default)]
    pub last_event_at: Option<jiff::Timestamp>,
}

impl CachedSession {
    /// The copy a tail answer makes; `None` for one with no event, which
    /// has no cursor.
    #[must_use]
    pub fn from_tail(
        window: &ReplayWindow,
        events: Vec<StoredEvent>,
        cut: Vec<CutOutput>,
    ) -> Option<Self> {
        let last = events.last()?;
        Some(Self {
            layout: LAYOUT,
            header: window.header.clone(),
            older_cursor: window.older_cursor,
            gap: window.gap,
            last_seq: last.seq,
            last_event_at: Some(last.timestamp),
            events,
            cut,
        })
    }

    /// Adds the stored `events` newer than the copy, and the `cut` results
    /// among them.
    pub fn append(&mut self, events: impl IntoIterator<Item = StoredEvent>, cut: &[CutOutput]) {
        for event in events {
            if event.seq <= self.last_seq || event.payload.is_transient() {
                continue;
            }
            self.last_seq = event.seq;
            self.last_event_at = Some(event.timestamp);
            self.events.push(event);
        }
        for output in cut {
            if !self.cut.iter().any(|kept| kept.seq == output.seq) {
                self.cut.push(*output);
            }
        }
    }

    /// The deliveries that fold this copy into a store as a tail answer of
    /// the subscription's first generation: a rebuild with the window, the
    /// events, and its end. A resume from `last_seq` continues it.
    #[must_use]
    pub fn deliveries(&self, session_id: SessionId) -> Vec<ClientDelivery> {
        let final_seq = self.last_seq;
        let mut deliveries = Vec::with_capacity(self.events.len() + 2);
        deliveries.push(ClientDelivery::ReplayStart {
            session_id,
            generation: 0,
            final_seq,
            rebuild: true,
            history: Some(Box::new(ReplayHistory {
                window: Some(ReplayWindow {
                    header: self.header.clone(),
                    older_cursor: self.older_cursor,
                    gap: self.gap,
                }),
                cut: self.cut.clone(),
            })),
        });
        deliveries.extend(self.events.iter().map(|event| ClientDelivery::ReplayEvent {
            session_id,
            generation: 0,
            final_seq,
            event: Box::new(event.clone()),
        }));
        deliveries.push(ClientDelivery::ReplayEnd {
            session_id,
            generation: 0,
            final_seq,
        });
        deliveries
    }

    /// Reads a copy written by [`Self::to_json`]; one of another layout or
    /// that does not parse is `None`.
    #[must_use]
    pub fn from_json(json: &str) -> Option<Self> {
        let copy: Self = serde_json::from_str(json).ok()?;
        (copy.layout == LAYOUT
            && !copy.events.is_empty()
            && copy.events.last()?.seq == copy.last_seq)
            .then_some(copy)
    }

    /// The copy as JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

/// What a [`Recorder`] says the client must do with the store on disk.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// Write this copy, unless the stored one is newer (`last_seq`).
    Write {
        session: SessionId,
        json: String,
        last_seq: u64,
        /// When the event at `last_seq` was written: kept beside it for
        /// the service worker, which asks the daemon for what follows.
        last_event_at: Option<jiff::Timestamp>,
    },
    /// Delete the session's copy.
    Drop { session: SessionId },
}

/// What a replay in flight adds to a copy when it ends.
#[derive(Debug)]
enum Staging {
    /// A tail answer, which replaces the copy.
    Tail {
        window: ReplayWindow,
        events: Vec<StoredEvent>,
        cut: Vec<CutOutput>,
    },
    /// Events after the copy's cursor.
    Append {
        events: Vec<StoredEvent>,
        cut: Vec<CutOutput>,
    },
}

#[derive(Debug, Default)]
struct Entry {
    copy: Option<CachedSession>,
    staging: Option<Staging>,
    /// Changed since the last [`Recorder::take_changes`].
    dirty: bool,
    /// The kept copy must go.
    dropped: bool,
}

/// Builds each session's copy from the deliveries of a connection: only
/// committed stored events, never the live output of a reply still
/// streaming. Sessions are told apart by id; a session with no copy and no
/// tail answer in flight records nothing.
#[derive(Debug, Default)]
pub struct Recorder {
    sessions: HashMap<SessionId, Entry>,
}

impl Recorder {
    /// Holds `copy`, read from the device, so what arrives after it is
    /// added to it.
    pub fn seed(&mut self, session: SessionId, copy: CachedSession) {
        self.sessions.insert(
            session,
            Entry {
                copy: Some(copy),
                ..Entry::default()
            },
        );
    }

    /// Holds `copy` as [`Self::seed`] does, and writes it on the next
    /// [`Self::take_changes`] (a copy the inbox merge changed).
    pub fn seed_changed(&mut self, session: SessionId, copy: CachedSession) {
        self.sessions.insert(
            session,
            Entry {
                copy: Some(copy),
                dirty: true,
                ..Entry::default()
            },
        );
    }

    /// Whether a copy of `session` is held.
    #[must_use]
    pub fn holds(&self, session: SessionId) -> bool {
        self.sessions
            .get(&session)
            .is_some_and(|entry| entry.copy.is_some())
    }

    /// Notes a delivery. Returns whether it changed a copy, so the client
    /// can schedule a write.
    pub fn observe(&mut self, delivery: &ClientDelivery) -> bool {
        match delivery {
            ClientDelivery::ReplayStart {
                session_id,
                rebuild,
                history,
                ..
            } => {
                let entry = self.sessions.entry(*session_id).or_default();
                entry.staging = match (rebuild, history) {
                    (true, Some(history)) => Some(Staging::Tail {
                        window: history.window.clone().unwrap_or_default(),
                        events: Vec::new(),
                        cut: history.cut.clone(),
                    }),
                    // A whole replay is not a window: nothing to keep.
                    (true, None) => {
                        entry.drop_copy();
                        None
                    }
                    (false, history) if entry.copy.is_some() => Some(Staging::Append {
                        events: Vec::new(),
                        cut: history.as_ref().map(|h| h.cut.clone()).unwrap_or_default(),
                    }),
                    (false, _) => None,
                };
                entry.dirty || entry.dropped
            }
            ClientDelivery::ReplayEvent {
                session_id, event, ..
            } => {
                if let Some(entry) = self.sessions.get_mut(session_id)
                    && let Some(Staging::Tail { events, .. } | Staging::Append { events, .. }) =
                        &mut entry.staging
                    && !event.payload.is_transient()
                {
                    events.push((**event).clone());
                }
                false
            }
            ClientDelivery::ReplayEnd { session_id, .. } => {
                let Some(entry) = self.sessions.get_mut(session_id) else {
                    return false;
                };
                match entry.staging.take() {
                    Some(Staging::Tail {
                        window,
                        events,
                        cut,
                    }) => {
                        entry.copy = CachedSession::from_tail(&window, events, cut);
                        entry.dropped = entry.copy.is_none();
                        entry.dirty = true;
                    }
                    Some(Staging::Append { events, cut }) => {
                        if let Some(copy) = &mut entry.copy {
                            let before = copy.last_seq;
                            copy.append(events, &cut);
                            entry.dirty |= copy.last_seq != before;
                        }
                    }
                    None => {}
                }
                entry.dirty || entry.dropped
            }
            ClientDelivery::Live { message, .. } => {
                use cookie_agent_protocol::EventSubscriptionMessage as Message;
                match message.as_ref() {
                    Message::Event { event } => {
                        let Some(entry) = self.sessions.get_mut(&event.session_id) else {
                            return false;
                        };
                        // Events during a replay are held back by the
                        // client until it ends.
                        let (Some(copy), None) = (&mut entry.copy, &entry.staging) else {
                            return false;
                        };
                        if event.seq <= copy.last_seq || event.payload.is_transient() {
                            return false;
                        }
                        // As the display view sends it: a long tool result cut.
                        let (event, cut) =
                            match cookie_agent_protocol::display_view::cut_result(event) {
                                Some((event, cut)) => (event, vec![cut]),
                                None => ((**event).clone(), Vec::new()),
                            };
                        copy.append([event], &cut);
                        entry.dirty = true;
                        true
                    }
                    // A revert cut the log: the daemon replays in full next.
                    Message::Rewound { session_id, .. } => {
                        if let Some(entry) = self.sessions.get_mut(session_id) {
                            entry.drop_copy();
                            return true;
                        }
                        false
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// Release a settled session's in-memory copy. Leave pending changes
    /// for the next flush; the database evicts clean copies independently.
    pub fn release(&mut self, session: SessionId) {
        if self
            .sessions
            .get(&session)
            .is_some_and(|entry| !entry.dirty && !entry.dropped)
        {
            self.sessions.remove(&session);
        }
    }

    /// Stops keeping `session`: it was deleted or archived, or its tree
    /// left the recent ones. The copy on the device goes on the next
    /// [`Self::take_changes`].
    pub fn forget(&mut self, session: SessionId) {
        if let Some(entry) = self.sessions.get_mut(&session) {
            entry.drop_copy();
        }
    }

    /// What to write now: each changed copy as JSON, and the copies to
    /// delete, including any over [`SESSION_LIMIT_BYTES`].
    pub fn take_changes(&mut self) -> Vec<Change> {
        let mut changes = Vec::new();
        for (session, entry) in &mut self.sessions {
            if entry.dropped {
                entry.dropped = false;
                entry.dirty = false;
                changes.push(Change::Drop { session: *session });
            } else if entry.dirty {
                entry.dirty = false;
                let Some(copy) = &entry.copy else {
                    continue;
                };
                let json = copy.to_json();
                if json.len() as u64 > SESSION_LIMIT_BYTES {
                    entry.copy = None;
                    changes.push(Change::Drop { session: *session });
                } else {
                    changes.push(Change::Write {
                        session: *session,
                        json,
                        last_seq: copy.last_seq,
                        last_event_at: copy.last_event_at,
                    });
                }
            }
        }
        self.sessions
            .retain(|_, entry| entry.copy.is_some() || entry.staging.is_some());
        changes
    }
}

impl Entry {
    fn drop_copy(&mut self) {
        if self.copy.take().is_some() {
            self.dropped = true;
        }
        self.dirty = false;
    }
}

/// What the service worker left in the inbox for one session when a push
/// woke it (offline web app spec section 5.3): the daemon's answer as it
/// came, and what the worker asked with.
#[derive(Clone, Debug, PartialEq)]
pub struct InboxEntry {
    /// The cursor the worker asked from; `None` when it asked for a tail.
    pub cursor: Option<u64>,
    /// The timestamp of the event at `cursor`, as the page kept it.
    pub cursor_timestamp: Option<jiff::Timestamp>,
    /// The JSON of the daemon's `event.subscribe` answer.
    pub answer: String,
}

/// The copy of a session once an inbox `entry` is folded into `copy` (the
/// copy kept, if any), or `None` when the entry changes nothing and only
/// needs deleting:
///
/// - an answer that is a tail replaces the copy, unless the copy reaches as
///   far (an entry older than the copy is discarded), and makes one where
///   there was none;
/// - an answer that reads on from a cursor appends its events after the
///   copy's `last_seq`, provided it asked from where the copy is or was: a
///   cursor beyond the copy, or one at its end whose timestamp is not the
///   copy's (a revert replaced the event), is discarded, as is an answer
///   with no copy to continue;
/// - a `stale_cursor`, one page of many (`has_more`), an answer with no
///   readable event, or JSON that is no answer is discarded.
#[must_use]
pub fn merge_inbox(copy: Option<&CachedSession>, entry: &InboxEntry) -> Option<CachedSession> {
    let answer = cookie_agent_protocol_transport::read_history_answer(&entry.answer)?;
    if answer.stale_cursor || answer.has_more {
        return None;
    }
    let newest = answer.events.last()?.seq;
    match answer.window {
        Some(window) => {
            if copy.is_some_and(|copy| newest <= copy.last_seq) {
                return None;
            }
            CachedSession::from_tail(&window, answer.events, answer.cut)
        }
        None => {
            let mut merged = copy?.clone();
            let cursor = entry.cursor?;
            if cursor > merged.last_seq
                || (cursor == merged.last_seq
                    && entry.cursor_timestamp.is_some()
                    && entry.cursor_timestamp != merged.last_event_at)
            {
                return None;
            }
            let before = merged.last_seq;
            merged.append(answer.events, &answer.cut);
            (merged.last_seq != before).then_some(merged)
        }
    }
}

/// What the index of a daemon's copies says of one.
#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    pub session: String,
    /// The root of the session's tree.
    pub root: String,
    pub bytes: u64,
    /// When the page last viewed the session (milliseconds).
    pub viewed_at: f64,
}

/// The copies to delete so one daemon keeps the sessions of its
/// `keep_trees` most recently viewed trees, within `limit` bytes: past the
/// limit, the least recently viewed trees go first. A tree is as recent as
/// its newest session.
#[must_use]
pub fn evictions(kept: &[Kept], keep_trees: usize, limit: u64) -> Vec<String> {
    let mut trees: Vec<(&str, f64, u64)> = Vec::new();
    for entry in kept {
        match trees.iter_mut().find(|(root, ..)| *root == entry.root) {
            Some((_, viewed_at, bytes)) => {
                *viewed_at = viewed_at.max(entry.viewed_at);
                *bytes += entry.bytes;
            }
            None => trees.push((&entry.root, entry.viewed_at, entry.bytes)),
        }
    }
    // Newest first; ties by root, so the choice is the same every time.
    trees.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let mut total = 0;
    let mut going = HashSet::new();
    for (index, (root, _, bytes)) in trees.iter().enumerate() {
        if index >= keep_trees || total + bytes > limit {
            going.insert(*root);
        } else {
            total += bytes;
        }
    }
    kept.iter()
        .filter(|entry| going.contains(entry.root.as_str()))
        .map(|entry| entry.session.clone())
        .collect()
}

/// [`evictions`] with the number of trees a client keeps subscribed and the
/// daemon limit.
#[must_use]
pub fn evictions_by_default(kept: &[Kept]) -> Vec<String> {
    evictions(kept, RECENT_SUBSCRIBED_TREES, DAEMON_LIMIT_BYTES)
}

/// Whether a copy replaces the one stored: never one whose `last_seq` is
/// older, as another tab of the page may have written further.
#[must_use]
pub fn replaces(stored_last_seq: Option<u64>, new_last_seq: u64) -> bool {
    stored_last_seq.is_none_or(|stored| new_last_seq >= stored)
}

/// What a connection's `store_id` says of the copies kept under its URL.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StoreVerdict {
    /// They are the daemon's, or cannot be checked: keep them.
    Keep,
    /// The daemon names itself for the first time: keep them under it.
    Record(String),
    /// Another daemon is at this address now: delete them.
    Drop,
}

/// Compares the id the copies were kept under (`kept`) with the one the
/// daemon's hello announces. A hello with none cannot verify anything, so
/// it keeps what it finds.
#[must_use]
pub fn store_verdict(kept: Option<&str>, announced: Option<&str>) -> StoreVerdict {
    match (kept, announced) {
        (_, None) => StoreVerdict::Keep,
        (None, Some(id)) => StoreVerdict::Record(id.to_owned()),
        (Some(kept), Some(id)) if kept == id => StoreVerdict::Keep,
        (Some(_), Some(_)) => StoreVerdict::Drop,
    }
}

/// The key a session's copy is kept under: its daemon's URL and its id.
#[must_use]
pub fn session_key(url: &str, session: SessionId) -> String {
    format!("{url}\n{session}")
}

/// The range of keys that holds every copy of the daemon at `url`: a URL
/// that is the start of another's (`:1` and `:10`) is not in it.
#[must_use]
pub fn daemon_keys(url: &str) -> (String, String) {
    (format!("{url}\n"), format!("{url}\n\u{ffff}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept(session: &str, root: &str, bytes: u64, viewed_at: f64) -> Kept {
        Kept {
            session: session.into(),
            root: root.into(),
            bytes,
            viewed_at,
        }
    }

    #[test]
    fn the_nine_oldest_trees_go_and_a_tree_is_as_recent_as_its_newest_session() {
        let mut entries = Vec::new();
        // Ten trees, each viewed later than the one before; the first tree's
        // subagent was viewed last of all.
        for tree in 0..10 {
            entries.push(kept(
                &format!("root{tree}"),
                &format!("t{tree}"),
                10,
                tree as f64,
            ));
        }
        entries.push(kept("child0", "t0", 10, 100.0));
        let mut going = evictions(&entries, 8, u64::MAX);
        going.sort();
        // t1 and t2 are the least recently viewed; t0 stays for its child.
        assert_eq!(going, ["root1", "root2"]);
    }

    #[test]
    fn over_the_limit_the_least_recently_viewed_trees_go_first() {
        let entries = [
            kept("a", "a", 40, 3.0),
            kept("b", "b", 40, 2.0),
            kept("c", "c", 40, 1.0),
        ];
        assert_eq!(evictions(&entries, 8, 100), ["c"]);
        assert_eq!(evictions(&entries, 8, 120), Vec::<String>::new());
        // A tree larger than the whole limit cannot stay at all.
        assert_eq!(evictions(&[kept("x", "x", 200, 1.0)], 8, 100), ["x"]);
    }

    #[test]
    fn a_copy_never_replaces_a_newer_one() {
        assert!(replaces(None, 5));
        assert!(replaces(Some(5), 5));
        assert!(replaces(Some(5), 6));
        assert!(!replaces(Some(6), 5));
    }

    #[test]
    fn only_a_different_announced_id_drops_the_copies() {
        assert_eq!(store_verdict(Some("a"), Some("a")), StoreVerdict::Keep);
        assert_eq!(store_verdict(Some("a"), Some("b")), StoreVerdict::Drop);
        assert_eq!(store_verdict(Some("a"), None), StoreVerdict::Keep);
        assert_eq!(store_verdict(None, None), StoreVerdict::Keep);
        assert_eq!(
            store_verdict(None, Some("b")),
            StoreVerdict::Record("b".into())
        );
    }

    #[test]
    fn one_daemons_keys_do_not_reach_a_url_it_is_the_start_of() {
        let session = SessionId::new_v7();
        let (from, to) = daemon_keys("ws://host:1");
        let own = session_key("ws://host:1", session);
        let other = session_key("ws://host:10", session);
        assert!(from <= own && own <= to);
        assert!(!(from <= other && other <= to));
    }
}
