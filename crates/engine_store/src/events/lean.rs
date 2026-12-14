//! History format 8's lean records (`docs/site/specs/lean-session-log.md`).
//!
//! A record of a format-8 log stores a value it repeats from elsewhere as a
//! reference, listed in its payload's `same_as` member and restored when the
//! line is read, before the payload is typed:
//!
//! ```json
//! {"at": "/presentation/title", "from": "/presentation/primary_argument",
//!  "before": "Run `", "after": "`"}
//! {"at": "/request/operation/resources/0/boundary/prefix",
//!  "seq": 18, "back": 1650, "from": "/presentation/primary_argument"}
//! ```
//!
//! `at` is where the value goes in this payload, as a member of an object;
//! `from` is where it is read, in this payload or, with `seq`, in the payload
//! of the log's record `seq`, whose line starts `back` bytes before this
//! one's. A string may be copied in part (`range`, in bytes) between
//! literal `before` and `after`. Entries apply in order, each reading what
//! those before it restored.
//!
//! A record refers only to an earlier one that was still open when it was
//! written (a tool call's start before it ended, an approval's request
//! before it was finalized), so a reader finds it among the open records it
//! keeps ([`Referents`]) or with one seek back through the file: never a scan.
//!
//! Nothing here depends on what a tool does: the writer looks for copies of
//! the strings it has at hand and stores only what saves bytes, and the
//! reader puts back exactly what was there.

use std::{
    collections::HashMap,
    fs::File,
    io::{self, BufRead as _, BufReader, Seek as _, SeekFrom},
    path::Path,
    sync::Arc,
};

use serde_json::{Map, Value};

/// The payload member listing a record's references.
pub(crate) const SAME_AS: &str = "same_as";

/// How the member appears in a line, quotes included: within a JSON string a
/// quote is escaped, so these bytes only appear as a member's name.
const MARKER: &[u8] = b"\"same_as\":";

/// Strings shorter than this are not worth a reference.
const MIN_COPY: usize = 64;

/// Open records a writer or reader keeps, beyond which it lets go of the
/// oldest: a reader then seeks for them, and a writer stores copies again.
const MAX_OPEN: usize = 1024;

/// How deep a chain of references may go: an approval's step refers to its
/// request, which refers to its tool call's start.
const MAX_DEPTH: usize = 4;

/// Whether `line` may hold references, so it has to be restored before it is
/// typed.
pub(crate) fn has_references(line: &[u8]) -> bool {
    memchr::memmem::find(line, MARKER).is_some()
}

/// A record others may refer to: its sequence, where its line starts, and
/// its payload as read (references restored).
#[derive(Clone, Debug)]
pub(crate) struct Referent {
    pub(crate) seq: u64,
    pub(crate) start: Option<u64>,
    pub(crate) payload: Arc<Value>,
}

/// What a referent is open under: a tool call's start, by its call's ID, or
/// an approval's request, by the approval's ID.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum Key {
    Call(String),
    Approval(String),
}

/// What a payload opens or closes, by its type.
enum Role {
    Opens(Key),
    Closes(Key),
    Neither,
}

fn role(payload: &Value) -> Role {
    let string = |pointer: &str| payload.pointer(pointer).and_then(Value::as_str);
    match string("/type") {
        Some("tool_call_started") => string("/tool_call_id")
            .map_or(Role::Neither, |id| Role::Opens(Key::Call(id.to_owned()))),
        Some("tool_call_terminated") => string("/tool_call_id")
            .map_or(Role::Neither, |id| Role::Closes(Key::Call(id.to_owned()))),
        Some("approval_requested") => string("/request/approval_id").map_or(Role::Neither, |id| {
            Role::Opens(Key::Approval(id.to_owned()))
        }),
        Some("approval_finalized") => string("/approval_id").map_or(Role::Neither, |id| {
            Role::Closes(Key::Approval(id.to_owned()))
        }),
        _ => Role::Neither,
    }
}

/// Whether a record of type `tag` may close one.
pub(crate) fn may_close(tag: &str) -> bool {
    matches!(tag, "tool_call_terminated" | "approval_finalized")
}

/// The open records of a log, by what they are open under.
#[derive(Clone, Debug, Default)]
pub(crate) struct Referents {
    open: HashMap<Key, Referent>,
    /// Sequence order of what `open` holds, oldest first, for letting go.
    order: std::collections::VecDeque<(u64, Key)>,
}

impl Referents {
    /// Notes the record `seq`, whose line starts at `start`, with its payload
    /// as read: one that opens a referent is kept, one that closes it lets it
    /// go.
    pub(crate) fn note(&mut self, seq: u64, start: Option<u64>, payload: &Value) {
        if matches!(role(payload), Role::Opens(_)) {
            self.note_value(seq, start, payload.clone());
        } else {
            self.note_value(seq, start, Value::Null);
            if let Role::Closes(key) = role(payload) {
                self.close(&key);
            }
        }
    }

    /// [`Self::note`] of a payload the caller no longer needs.
    pub(crate) fn note_value(&mut self, seq: u64, start: Option<u64>, payload: Value) {
        match role(&payload) {
            Role::Opens(key) => {
                if self.open.len() >= MAX_OPEN {
                    while let Some((_, oldest)) = self.order.pop_front() {
                        if self.open.remove(&oldest).is_some() {
                            break;
                        }
                    }
                }
                self.order.push_back((seq, key.clone()));
                self.open.insert(
                    key,
                    Referent {
                        seq,
                        start,
                        payload: Arc::new(payload),
                    },
                );
            }
            Role::Closes(key) => self.close(&key),
            Role::Neither => {}
        }
    }

    fn close(&mut self, key: &Key) {
        if self.open.remove(key).is_some() && self.order.len() > 2 * self.open.len() + 16 {
            let open = &self.open;
            self.order
                .retain(|(seq, key)| open.get(key).is_some_and(|kept| kept.seq == *seq));
        }
    }

    /// The open record `seq`, if kept.
    fn by_seq(&self, seq: u64) -> Option<&Referent> {
        // Few records are open at once.
        self.open.values().find(|referent| referent.seq == seq)
    }

    /// Lets go of every record.
    pub(crate) fn clear(&mut self) {
        self.open.clear();
        self.order.clear();
    }
}

// --- Writing -------------------------------------------------------------

/// One string a value may copy: where it is, and in which record.
struct Source<'a> {
    pointer: String,
    text: &'a str,
    referent: Option<(u64, u64)>,
}

/// Rewrites `payload`, the record `seq`'s about to be stored with its line
/// at `start` (when the file's layout is known), to refer to what it repeats
/// of itself or of the open records in `referents`, and notes it there. The
/// payload is what the record holds, references restored; the stored form
/// is returned in its place.
pub(crate) fn encode(payload: &mut Value, seq: u64, start: Option<u64>, referents: &mut Referents) {
    match payload.get("type").and_then(Value::as_str) {
        Some("tool_call_started" | "approval_requested" | "approval_step") => {}
        Some(tag) if may_close(tag) => {
            referents.note(seq, start, payload);
            return;
        }
        _ => return,
    }
    let full = payload.clone();
    let mut entries = Vec::new();
    match full.get("type").and_then(Value::as_str) {
        Some("tool_call_started") => encode_presentation(&full, &mut entries),
        Some("approval_requested") => {
            if let (Some(start), Some(call)) = (
                start,
                full.pointer("/request/tool_call_id")
                    .and_then(Value::as_str)
                    .and_then(|id| referents.open.get(&Key::Call(id.to_owned()))),
            ) && let Some(call_start) = call.start
                && call.seq < seq
                && call_start < start
            {
                let mut sources = Vec::new();
                for pointer in ["/presentation/primary_argument", "/presentation/arguments"] {
                    if let Some(value) = call.payload.pointer(pointer) {
                        strings(
                            value,
                            pointer.to_owned(),
                            &mut |pointer, text| {
                                sources.push(Source {
                                    pointer,
                                    text,
                                    referent: Some((call.seq, start - call_start)),
                                });
                            },
                            false,
                        );
                    }
                }
                if let Some(request) = full.get("request") {
                    let mut targets = Vec::new();
                    strings(
                        request,
                        "/request".to_owned(),
                        &mut |pointer, text| targets.push((pointer, text)),
                        true,
                    );
                    for (pointer, text) in targets {
                        if let Some(entry) = best_copy(&pointer, text, &sources) {
                            entries.push(entry);
                        }
                    }
                }
            }
        }
        Some("approval_step") => {
            if let (Some(start), Some(request)) = (
                start,
                full.get("approval_id")
                    .and_then(Value::as_str)
                    .and_then(|id| referents.open.get(&Key::Approval(id.to_owned()))),
            ) && let Some(request_start) = request.start
                && request.seq < seq
                && request_start < start
                && let Some(evaluations) = full.pointer("/step/decision/evaluations")
                && evaluations.as_array().is_some_and(|list| !list.is_empty())
                && request.payload.pointer("/request/evaluations") == Some(evaluations)
            {
                entries.push(Entry {
                    at: "/step/decision/evaluations".to_owned(),
                    from: "/request/evaluations".to_owned(),
                    referent: Some((request.seq, start - request_start)),
                    range: None,
                    before: String::new(),
                    after: String::new(),
                });
            }
        }
        _ => {}
    }
    referents.note(seq, start, &full);
    if entries.is_empty() {
        return;
    }
    for entry in &entries {
        remove(payload, &entry.at);
    }
    if let Some(object) = payload.as_object_mut() {
        object.insert(
            SAME_AS.to_owned(),
            Value::Array(entries.iter().map(Entry::to_value).collect()),
        );
    }
}

/// A tool call's title and primary argument, which repeat its arguments.
fn encode_presentation(full: &Value, entries: &mut Vec<Entry>) {
    let Some(presentation) = full.get("presentation") else {
        return;
    };
    let mut sources = Vec::new();
    if let Some(arguments) = presentation.get("arguments") {
        strings(
            arguments,
            "/presentation/arguments".to_owned(),
            &mut |pointer, text| {
                sources.push(Source {
                    pointer,
                    text,
                    referent: None,
                });
            },
            false,
        );
    }
    let primary = presentation.get("primary_argument").and_then(Value::as_str);
    if let Some(primary) = primary
        && let Some(entry) = best_copy("/presentation/primary_argument", primary, &sources)
    {
        entries.push(entry);
    }
    // The title is restored after the primary argument, so it may copy it.
    if let Some(primary) = primary {
        sources.push(Source {
            pointer: "/presentation/primary_argument".to_owned(),
            text: primary,
            referent: None,
        });
    }
    if let Some(title) = presentation.get("title").and_then(Value::as_str)
        && let Some(entry) = best_copy("/presentation/title", title, &sources)
    {
        entries.push(entry);
    }
}

/// Calls `visit` with each string of `value` and its pointer under `at`:
/// only strings that are members of objects when `members_only`, as a
/// reference restores one by inserting it.
fn strings<'a>(
    value: &'a Value,
    at: String,
    visit: &mut dyn FnMut(String, &'a str),
    members_only: bool,
) {
    match value {
        Value::String(text) => visit(at, text),
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                if members_only && item.is_string() {
                    continue;
                }
                strings(item, format!("{at}/{index}"), visit, members_only);
            }
        }
        Value::Object(members) => {
            for (name, member) in members {
                strings(
                    member,
                    format!("{at}/{}", escape(name)),
                    visit,
                    members_only,
                );
            }
        }
        _ => {}
    }
}

fn escape(name: &str) -> String {
    name.replace('~', "~0").replace('/', "~1")
}

/// One reference, as the writer builds it.
struct Entry {
    at: String,
    from: String,
    referent: Option<(u64, u64)>,
    range: Option<(usize, usize)>,
    before: String,
    after: String,
}

impl Entry {
    fn to_value(&self) -> Value {
        let mut entry = Map::new();
        entry.insert("at".into(), self.at.clone().into());
        if let Some((seq, back)) = self.referent {
            entry.insert("seq".into(), seq.into());
            entry.insert("back".into(), back.into());
        }
        entry.insert("from".into(), self.from.clone().into());
        if let Some((start, end)) = self.range {
            entry.insert("range".into(), Value::from(vec![start, end]));
        }
        if !self.before.is_empty() {
            entry.insert("before".into(), self.before.clone().into());
        }
        if !self.after.is_empty() {
            entry.insert("after".into(), self.after.clone().into());
        }
        Value::Object(entry)
    }

    /// Bytes the entry takes in the line, its separator included.
    fn cost(&self) -> usize {
        self.to_value().to_string().len() + 1
    }
}

/// The cheapest reference that puts `target` at `at` from one of `sources`,
/// when it saves bytes.
fn best_copy(at: &str, target: &str, sources: &[Source<'_>]) -> Option<Entry> {
    if target.len() < MIN_COPY {
        return None;
    }
    sources
        .iter()
        .filter_map(|source| {
            let (range, before, after) = splice(target, source.text)?;
            let entry = Entry {
                at: at.to_owned(),
                from: source.pointer.clone(),
                referent: source.referent,
                range,
                before: before.to_owned(),
                after: after.to_owned(),
            };
            let cost = entry.cost();
            (cost + MIN_COPY / 4 < target.len()).then_some((cost, entry))
        })
        .min_by_key(|(cost, _)| *cost)
        .map(|(_, entry)| entry)
}

/// How `target` is made of part of `source`: the byte range copied (`None`
/// for all of it) and the text before and after it.
#[allow(clippy::type_complexity)]
fn splice<'t>(target: &'t str, source: &str) -> Option<(Option<(usize, usize)>, &'t str, &'t str)> {
    if source.len() < MIN_COPY / 2 {
        return None;
    }
    if let Some(at) = target.find(source) {
        return Some((None, &target[..at], &target[at + source.len()..]));
    }
    if let Some(at) = source.find(target) {
        return Some((Some((at, at + target.len())), "", ""));
    }
    // The longest start of `source` that `target` holds, as a title that
    // shortens a command does.
    let boundaries = source
        .char_indices()
        .map(|(index, _)| index)
        .skip(1)
        .chain(std::iter::once(source.len()))
        .collect::<Vec<_>>();
    let holds = |count: usize| target.contains(&source[..boundaries[count]]);
    if boundaries.is_empty() || !holds(0) {
        return None;
    }
    let (mut held, mut missing) = (0, boundaries.len());
    while missing - held > 1 {
        let middle = held + (missing - held) / 2;
        if holds(middle) {
            held = middle;
        } else {
            missing = middle;
        }
    }
    let end = boundaries[held];
    if end < MIN_COPY / 2 {
        return None;
    }
    let at = target.find(&source[..end])?;
    Some((Some((0, end)), &target[..at], &target[at + end..]))
}

/// Removes the member at `pointer`.
fn remove(payload: &mut Value, pointer: &str) {
    let Some((parent, name)) = split(pointer) else {
        return;
    };
    if let Some(Value::Object(members)) = payload.pointer_mut(parent) {
        members.remove(&name);
    }
}

/// A pointer's parent and the name of its last member, unescaped.
fn split(pointer: &str) -> Option<(&str, String)> {
    let at = pointer.rfind('/')?;
    Some((
        &pointer[..at],
        pointer[at + 1..].replace("~1", "/").replace("~0", "~"),
    ))
}

// --- Reading -------------------------------------------------------------

/// Where a reader finds the record a reference names.
pub(crate) trait Resolve {
    /// The payload of the log's record `seq`, as read, whose line starts at
    /// `start`, or `None` when the reader cannot find it.
    fn payload(&mut self, seq: u64, start: Option<u64>, depth: usize) -> Option<Arc<Value>>;

    /// The content of blob `digest`, for a record read to resolve another.
    fn fetch(&mut self, digest: &str) -> io::Result<Vec<u8>>;
}

/// Restores the references of `payload`, the payload of a line that starts
/// at `start` (when known), taking the records they name from `resolve`.
pub(crate) fn restore(
    payload: &mut Value,
    start: Option<u64>,
    resolve: &mut dyn Resolve,
) -> Result<(), String> {
    restore_at(payload, start, resolve, 0)
}

fn restore_at(
    payload: &mut Value,
    start: Option<u64>,
    resolve: &mut dyn Resolve,
    depth: usize,
) -> Result<(), String> {
    let Some(entries) = payload
        .as_object_mut()
        .and_then(|members| members.remove(SAME_AS))
    else {
        return Ok(());
    };
    let Value::Array(entries) = entries else {
        return Err("`same_as` is not a list".into());
    };
    let mut fetched: Option<(u64, Arc<Value>)> = None;
    for entry in entries {
        let at = entry
            .get("at")
            .and_then(Value::as_str)
            .ok_or("a reference names no `at`")?;
        let from = entry
            .get("from")
            .and_then(Value::as_str)
            .ok_or("a reference names no `from`")?;
        let source = match entry.get("seq").and_then(Value::as_u64) {
            None => payload.pointer(from).cloned(),
            Some(seq) => {
                if depth >= MAX_DEPTH {
                    return Err(format!("references nest deeper than {MAX_DEPTH}"));
                }
                let referent = match &fetched {
                    Some((fetched_seq, value)) if *fetched_seq == seq => Arc::clone(value),
                    _ => {
                        let back = entry.get("back").and_then(Value::as_u64);
                        let referent_start = start
                            .zip(back)
                            .and_then(|(start, back)| start.checked_sub(back));
                        let value = resolve
                            .payload(seq, referent_start, depth + 1)
                            .ok_or_else(|| format!("record {seq} it refers to cannot be read"))?;
                        fetched = Some((seq, Arc::clone(&value)));
                        value
                    }
                };
                referent.pointer(from).cloned()
            }
        };
        let source = source.ok_or_else(|| format!("`{from}` it refers to is absent"))?;
        let value = copy(&entry, source)?;
        let (parent, name) = split(at).ok_or_else(|| format!("`{at}` is not a pointer"))?;
        match payload.pointer_mut(parent) {
            Some(Value::Object(members)) => {
                members.insert(name, value);
            }
            _ => return Err(format!("`{parent}` is not an object")),
        }
    }
    Ok(())
}

/// The value an entry restores from `source`.
fn copy(entry: &Value, source: Value) -> Result<Value, String> {
    let range = entry.get("range");
    let before = entry.get("before").and_then(Value::as_str);
    let after = entry.get("after").and_then(Value::as_str);
    if range.is_none() && before.is_none() && after.is_none() {
        return Ok(source);
    }
    let Value::String(text) = source else {
        return Err("a reference copies part of a value that is not a string".into());
    };
    let part = match range {
        None => text.as_str(),
        Some(range) => {
            let bound = |index: usize| {
                range
                    .get(index)
                    .and_then(Value::as_u64)
                    .and_then(|bound| usize::try_from(bound).ok())
            };
            let (Some(start), Some(end)) = (bound(0), bound(1)) else {
                return Err("a reference's range is not two offsets".into());
            };
            text.get(start..end)
                .ok_or("a reference's range lies outside its string")?
        }
    };
    Ok(Value::String(format!(
        "{}{part}{}",
        before.unwrap_or_default(),
        after.unwrap_or_default()
    )))
}

/// Restores references from the record the line was read as: for checking
/// that a line still reads as a record held in memory, which was checked
/// against the records it refers to when it was read.
pub(crate) fn restore_from(payload: &mut Value, record: &Value) -> Result<(), String> {
    let Some(Value::Array(entries)) = payload
        .as_object_mut()
        .and_then(|members| members.remove(SAME_AS))
    else {
        return Ok(());
    };
    for entry in entries {
        let at = entry
            .get("at")
            .and_then(Value::as_str)
            .ok_or("a reference names no `at`")?;
        let value = record
            .pointer(at)
            .cloned()
            .ok_or_else(|| format!("`{at}` is absent from the record"))?;
        let (parent, name) = split(at).ok_or_else(|| format!("`{at}` is not a pointer"))?;
        match payload.pointer_mut(parent) {
            Some(Value::Object(members)) => {
                members.insert(name, value);
            }
            _ => return Err(format!("`{parent}` is not an object")),
        }
    }
    Ok(())
}

/// Reads the line of the file at `path` that starts at `start`, whole.
pub(crate) fn read_line_at(path: &Path, start: u64) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut line = Vec::new();
    BufReader::new(file).read_until(b'\n', &mut line)?;
    if line.pop() != Some(b'\n') {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    Ok(line)
}

/// The payload of `line`, which must be the record `seq`, as read: the
/// values it keeps in blobs read back and its own references restored, both
/// through `resolve`.
pub(crate) fn read_referent(
    line: &[u8],
    seq: u64,
    start: u64,
    resolve: &mut dyn Resolve,
    depth: usize,
) -> Option<Value> {
    let mut value = serde_json::from_slice::<Value>(line).ok()?;
    if value.get("seq").and_then(Value::as_u64) != Some(seq) {
        return None;
    }
    let mut payload = value.as_object_mut()?.remove("payload")?;
    if super::blobs::has_references(line) {
        super::blobs::internalize(&mut payload, &mut |digest| resolve.fetch(digest)).ok()?;
    }
    restore_at(&mut payload, Some(start), resolve, depth).ok()?;
    Some(payload)
}

/// Resolves references among the open records a reader kept, and otherwise
/// with a seek back through the file at `path`.
pub(crate) struct FileResolver<'a> {
    pub(crate) path: &'a Path,
    pub(crate) referents: &'a Referents,
    pub(crate) fetch: &'a mut dyn FnMut(&str) -> io::Result<Vec<u8>>,
}

impl Resolve for FileResolver<'_> {
    fn payload(&mut self, seq: u64, start: Option<u64>, depth: usize) -> Option<Arc<Value>> {
        if let Some(referent) = self.referents.by_seq(seq) {
            return Some(Arc::clone(&referent.payload));
        }
        let start = start?;
        note_seek();
        let line = read_line_at(self.path, start).ok()?;
        read_referent(&line, seq, start, self, depth).map(Arc::new)
    }

    fn fetch(&mut self, digest: &str) -> io::Result<Vec<u8>> {
        (self.fetch)(digest)
    }
}

#[cfg(test)]
thread_local! {
    static SEEKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn note_seek() {
    #[cfg(test)]
    SEEKS.with(|seeks| seeks.set(seeks.get() + 1));
}

/// Test-only: the seeks this thread made for references since last asked.
#[cfg(test)]
pub(crate) fn take_seeks() -> usize {
    SEEKS.with(|seeks| seeks.replace(0))
}

/// Points the references of `line`, a line that will start at `start` in a
/// file being written, at where their records start in it (`start_of`).
/// Whether any changed.
pub(crate) fn rebase(line: &mut Value, start: u64, start_of: impl Fn(u64) -> Option<u64>) -> bool {
    let Some(Value::Array(entries)) = line.pointer_mut("/payload/same_as") else {
        return false;
    };
    let mut changed = false;
    for entry in entries {
        let Some(seq) = entry.get("seq").and_then(Value::as_u64) else {
            continue;
        };
        let Some(back) = start_of(seq).and_then(|referent| start.checked_sub(referent)) else {
            continue;
        };
        if entry.get("back").and_then(Value::as_u64) != Some(back) {
            entry["back"] = Value::from(back);
            changed = true;
        }
    }
    changed
}

/// Notes a record a reader typed straight from its line: a referent's
/// payload is kept as JSON, as a line holding references would have given
/// it.
pub(crate) fn note_record(
    referents: &mut Referents,
    seq: u64,
    start: Option<u64>,
    payload: &cookie_agent_protocol::EventPayload,
) {
    use cookie_agent_protocol::EventPayload;
    let id = |id: &dyn erased::Id| id.json();
    match payload {
        EventPayload::ToolCallStarted { .. } | EventPayload::ApprovalRequested { .. } => {
            if let Ok(value) =
                cookie_agent_protocol::write_stored_history(|| serde_json::to_value(payload))
            {
                referents.note(seq, start, &value);
            }
        }
        EventPayload::ToolCallTerminated { termination } => {
            if let Some(id) = id(&termination.tool_call_id) {
                referents.close(&Key::Call(id));
            }
        }
        EventPayload::ApprovalFinalized { approval_id, .. } => {
            if let Some(id) = id(approval_id) {
                referents.close(&Key::Approval(id));
            }
        }
        _ => {}
    }
}

mod erased {
    /// An ID as the string its JSON is.
    pub(super) trait Id {
        fn json(&self) -> Option<String>;
    }

    impl<T: serde::Serialize> Id for T {
        fn json(&self) -> Option<String> {
            match serde_json::to_value(self).ok()? {
                serde_json::Value::String(id) => Some(id),
                _ => None,
            }
        }
    }
}

#[cfg(test)]
mod tests;
