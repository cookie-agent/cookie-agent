//! Markdown kept in a renderer-neutral form: the source text and its
//! pulldown-cmark events, split into top-level blocks and parsed
//! incrementally while text streams in. Each client renders the blocks its
//! own way and may keep what it derives from a settled block in that block's
//! [`RendererCache`].

use std::{
    any::Any,
    collections::{BTreeMap, BTreeSet},
    hash::BuildHasher,
    sync::{Arc, OnceLock},
};

use pulldown_cmark::{BrokenLink, CowStr, Event, LinkType, Options, Parser, Tag, TagEnd};

#[derive(Clone, Debug, Default)]
pub struct MarkdownDocument {
    source: String,
    stable_prefix_len: usize,
    stable_blocks: Vec<MarkdownBlock>,
    tail_blocks: Vec<MarkdownBlock>,
    stable_reference_definitions: BTreeMap<String, ReferenceDefinition>,
    reference_definitions: BTreeMap<String, ReferenceDefinition>,
    stable_reference_dependencies: BTreeSet<String>,
    /// The open tail's last block while it is a paragraph, list or table
    /// that streams line by line.
    open_block: Option<OpenBlock>,
    /// No more text follows: the open tail renders and caches like the
    /// stable prefix. Cleared by [`Self::append`].
    finished: bool,
    parse_passes: u64,
    parsed_bytes: u64,
    reference_reparses: u64,
}

/// One top-level block of a [`MarkdownDocument`]: its kind, its source, and
/// its pulldown-cmark events.
#[derive(Clone, Debug)]
pub struct MarkdownBlock {
    kind: MarkdownBlockKind,
    events: Vec<Event<'static>>,
    source: Arc<str>,
    content_hash: u64,
    content_len: usize,
    renderer_cache: RendererCache,
}

impl MarkdownBlock {
    pub const fn kind(&self) -> MarkdownBlockKind {
        self.kind
    }

    /// The block's events, soft breaks already turned into hard breaks.
    pub fn events(&self) -> &[Event<'static>] {
        &self.events
    }

    /// The block's source text.
    pub fn source(&self) -> &Arc<str> {
        &self.source
    }

    /// A hash of the block's source, for cache keys; compare the source too.
    pub const fn content_hash(&self) -> u64 {
        self.content_hash
    }

    /// The block's source length in bytes.
    pub const fn content_len(&self) -> usize {
        self.content_len
    }

    /// The renderer's cache of this block, shared by every clone of it.
    pub fn renderer_cache(&self) -> &RendererCache {
        &self.renderer_cache
    }
}

/// A slot where a client keeps what it derives from one block, such as its
/// rendered lines. It holds one value of the type the client first asks
/// for; clones of the block share it.
#[derive(Clone, Default)]
pub struct RendererCache(Arc<OnceLock<Arc<dyn Any + Send + Sync>>>);

impl RendererCache {
    /// The cache, created empty on first use. A slot already holding
    /// another type answers a fresh, unshared value.
    pub fn get_or_default<T: Any + Default + Send + Sync>(&self) -> Arc<T> {
        Arc::clone(
            self.0
                .get_or_init(|| Arc::new(T::default()) as Arc<dyn Any + Send + Sync>),
        )
        .downcast::<T>()
        .unwrap_or_default()
    }
}

impl std::fmt::Debug for RendererCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("RendererCache")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MarkdownBlockKind {
    Paragraph,
    Heading,
    Quote,
    Code,
    List,
    Table,
    Html,
    ThematicBreak,
    Other,
}

impl MarkdownDocument {
    pub fn new(source: String) -> Self {
        let mut document = Self {
            source,
            ..Self::default()
        };
        document.reparse_open_tail();
        document.fix_open_block();
        document
    }

    pub fn append(&mut self, delta: &str) {
        self.source.push_str(delta);
        self.finished = false;
        if !self.extend_open_fence(delta.len()) && !self.extend_open_block() {
            self.reparse_open_tail();
        }
        self.fix_open_block();
    }

    /// Append the last `appended` bytes of the source to an open tail that
    /// is one unclosed fenced code block, without parsing it again: its
    /// events are the opening tag, every byte after the opening line as one
    /// text event, and the closing tag, exactly as a parse would give while
    /// no line can close the fence. Reparsing instead would make a long
    /// streamed code block quadratic. False, changing nothing, whenever the
    /// appended text could do more than extend the code: a line that may
    /// close the fence, a carriage return or NUL, an unfinished last line
    /// of blanks, or an opening line still being written. The block gets a
    /// fresh renderer cache, as a parse would give it.
    fn extend_open_fence(&mut self, appended: usize) -> bool {
        let [block] = self.tail_blocks.as_mut_slice() else {
            return false;
        };
        let tail = &self.source[self.stable_prefix_len..];
        let previous_len = tail.len() - appended;
        if block.kind != MarkdownBlockKind::Code || block.content_len != previous_len {
            return false;
        }
        let fence = match tail.as_bytes().first() {
            Some(b'`') => '`',
            Some(b'~') => '~',
            _ => return false,
        };
        let Some(opening_end) = tail[..previous_len].find('\n') else {
            return false;
        };
        // Still open: the code runs to the end of the source, where a
        // closed block's code would stop before its closing line.
        let code_len = match block.events.as_slice() {
            [
                Event::Start(Tag::CodeBlock(pulldown_cmark::CodeBlockKind::Fenced(_))),
                Event::End(pulldown_cmark::TagEnd::CodeBlock),
            ] => 0,
            [
                Event::Start(Tag::CodeBlock(pulldown_cmark::CodeBlockKind::Fenced(_))),
                Event::Text(code),
                Event::End(pulldown_cmark::TagEnd::CodeBlock),
            ] => code.len(),
            _ => return false,
        };
        if opening_end + 1 + code_len != previous_len {
            return false;
        }
        // Every line the appended bytes touch, from the start of the line
        // they continue.
        let touched = tail[..previous_len]
            .rfind('\n')
            .map_or(previous_len, |index| index + 1);
        let may_close = tail[touched..].split_inclusive('\n').any(|line| {
            line.contains(['\r', '\0']) || line.trim_start_matches([' ', '\t']).starts_with(fence)
        });
        // A parse leaves out an unfinished last line of blanks.
        let blank_end = !tail.ends_with('\n')
            && tail[touched..]
                .rsplit('\n')
                .next()
                .is_some_and(|line| line.trim_start_matches([' ', '\t']).is_empty());
        if may_close || blank_end {
            return false;
        }
        let code = &tail[opening_end + 1..];
        let start = block.events[0].clone();
        let end = block.events[block.events.len() - 1].clone();
        block.events.clear();
        block.events.push(start);
        if !code.is_empty() {
            block
                .events
                .push(Event::Text(pulldown_cmark::CowStr::from(code.to_owned())));
        }
        block.events.push(end);
        block.source = Arc::from(tail);
        block.content_hash = foldhash::fast::FixedState::default().hash_one(tail);
        block.content_len = tail.len();
        block.renderer_cache = RendererCache::default();
        self.parse_passes = self.parse_passes.wrapping_add(1);
        self.parsed_bytes = self
            .parsed_bytes
            .wrapping_add((tail.len() - touched) as u64);
        true
    }

    /// Append to the open tail's last block, a paragraph, list or table
    /// ([`OpenBlock`]), by parsing only what follows its fixed lines and
    /// joining their events: each step then parses about one line rather
    /// than the whole block, which made a long block quadratic. False,
    /// changing nothing, when that text may not parse alike on its own:
    /// it ends the block, starts another, or could change a line before.
    fn extend_open_block(&mut self) -> bool {
        let Some(open) = self
            .open_block
            .as_ref()
            .filter(|open| open.fixed_events > 0)
        else {
            return false;
        };
        let tail = &self.source[self.stable_prefix_len..];
        let block = &tail[open.start..];
        let rest = &block[open.fixed..];
        if rest.is_empty() || !joins_alone(open.kind, rest) {
            return false;
        }
        let head = match open.kind {
            OpenKind::Table => table_head(block),
            _ => "",
        };
        let text = if head.is_empty() {
            std::borrow::Cow::Borrowed(rest)
        } else {
            std::borrow::Cow::Owned(format!("{head}{rest}"))
        };
        self.parse_passes = self.parse_passes.wrapping_add(1);
        self.parsed_bytes = self.parsed_bytes.wrapping_add(text.len() as u64);
        let footnotes = self.prefix_footnotes();
        let Some((events, end)) = parse_alone(&text, open.kind, &footnotes) else {
            return false;
        };
        let Some(inner) = inner_events(open.kind, &events) else {
            return false;
        };
        let end = open.fixed + end - head.len();
        let (start, fixed_events, kind) = (open.start, open.fixed_events, open.kind);
        let Some(last) = self.tail_blocks.last_mut() else {
            return false;
        };
        last.events.truncate(fixed_events);
        if kind == OpenKind::Paragraph {
            last.events.push(Event::HardBreak);
        }
        last.events.extend_from_slice(inner);
        last.events.extend(events.last().cloned());
        let source = &tail[start..start + end];
        last.source = Arc::from(source);
        last.content_hash = foldhash::fast::FixedState::default().hash_one(source);
        last.content_len = source.len();
        last.renderer_cache = RendererCache::default();
        true
    }

    /// Fix more of the open tail's last block ([`OpenBlock`]): its whole
    /// lines (for a list, its whole items) that no later text can change,
    /// once a parse of them on their own gives the very events the block
    /// shows for them.
    fn fix_open_block(&mut self) {
        let Some(open) = self.open_block.clone() else {
            return;
        };
        let block = &self.source[self.stable_prefix_len + open.start..];
        let after = &block[open.fixed..];
        let boundary = match open.kind {
            OpenKind::List { ordered, marker } => after
                .rmatch_indices('\n')
                .map(|(at, _)| at + 1)
                .find(|at| list_marker(&after[*at..]) == Some((ordered, marker))),
            OpenKind::Paragraph | OpenKind::Table => after.rfind('\n').map(|at| at + 1),
        };
        let Some(boundary) = boundary.filter(|boundary| *boundary >= open.retry_at) else {
            return;
        };
        let mid = &after[..boundary];
        let fixed_events = if !mid.contains("\\(")
            && !mid.contains("\\[")
            && !mid.contains("[^")
            && !has_blank_line(mid)
            && joins_alone(open.kind, mid)
        {
            let text = match open.kind {
                OpenKind::Table if open.fixed > 0 => format!("{}{mid}", table_head(block)),
                _ => mid.to_owned(),
            };
            self.parse_passes = self.parse_passes.wrapping_add(1);
            self.parsed_bytes = self.parsed_bytes.wrapping_add(text.len() as u64);
            let footnotes = self.prefix_footnotes();
            parse_alone(&text, open.kind, &footnotes).and_then(|(events, _)| {
                let shown = &self.tail_blocks.last()?.events;
                fixed_count(&open, mid, &events, shown)
            })
        } else {
            None
        };
        let Some(open) = self.open_block.as_mut() else {
            return;
        };
        match fixed_events {
            Some(count) => {
                open.fixed += boundary;
                open.fixed_events = count;
                open.retry_at = 1;
            }
            // Tried again only once the block has grown as much again, so
            // a block that never fixes costs no more than reparsing it.
            None => open.retry_at = boundary * 2,
        }
    }

    /// The footnotes the settled prefix defines, which a parse of the tail
    /// alone does not see.
    fn prefix_footnotes(&self) -> BTreeSet<String> {
        self.stable_reference_definitions
            .keys()
            .filter_map(|label| label.strip_prefix('^'))
            .map(str::to_owned)
            .collect()
    }

    /// Mark the document complete, so its last block — never promoted to
    /// the stable prefix, since more text could still extend it — renders
    /// through the stable block and highlight caches instead of being
    /// re-rendered and re-highlighted on every layout.
    #[must_use]
    pub fn finished(mut self) -> Self {
        self.finished = true;
        self
    }

    pub fn as_str(&self) -> &str {
        &self.source
    }

    pub fn stable_prefix_len(&self) -> usize {
        self.stable_prefix_len
    }

    pub fn parse_passes(&self) -> u64 {
        self.parse_passes
    }

    pub fn parsed_bytes(&self) -> u64 {
        self.parsed_bytes
    }

    pub fn reference_reparses(&self) -> u64 {
        self.reference_reparses
    }

    pub fn blocks(&self) -> impl Iterator<Item = &MarkdownBlock> {
        self.stable_blocks.iter().chain(&self.tail_blocks)
    }

    fn reparse_open_tail(&mut self) {
        let parsed = self.parse_from(self.stable_prefix_len);
        let effective_definitions = self.effective_definitions(&parsed.definitions);
        let references_changed = self
            .stable_reference_dependencies
            .iter()
            .any(|label| self.reference_definitions.get(label) != effective_definitions.get(label));
        if references_changed {
            self.reference_reparses = self.reference_reparses.wrapping_add(1);
            self.stable_prefix_len = 0;
            self.stable_blocks.clear();
            self.tail_blocks.clear();
            self.stable_reference_definitions.clear();
            self.reference_definitions.clear();
            self.stable_reference_dependencies.clear();
            self.open_block = None;
            let parsed = self.parse_from(0);
            self.reference_definitions = self.effective_definitions(&parsed.definitions);
            self.apply_parsed(parsed);
            return;
        }
        self.reference_definitions = effective_definitions;
        self.apply_parsed(parsed);
    }

    /// Parse the source from byte `start` on, in place.
    fn parse_from(&mut self, start: usize) -> ParsedDocument {
        let source = &self.source[start..];
        self.parse_passes = self.parse_passes.wrapping_add(1);
        self.parsed_bytes = self.parsed_bytes.wrapping_add(source.len() as u64);
        let footnotes = if start == 0 {
            BTreeSet::new()
        } else {
            self.prefix_footnotes()
        };
        parse_document(source, &footnotes)
    }

    fn effective_definitions(
        &self,
        tail_definitions: &[ParsedReferenceDefinition],
    ) -> BTreeMap<String, ReferenceDefinition> {
        let mut definitions = self.stable_reference_definitions.clone();
        for definition in tail_definitions {
            definitions
                .entry(definition.label.clone())
                .or_insert_with(|| definition.definition.clone());
        }
        definitions
    }

    /// Settle the blocks of `parsed`, a parse of the open tail.
    fn apply_parsed(&mut self, parsed: ParsedDocument) {
        let tail = &self.source[self.stable_prefix_len..];
        let split = settled_split(tail, &parsed.blocks);
        let previous = self.open_block.take();
        self.open_block = parsed.blocks.last().and_then(|last| {
            let start = last.range.start;
            let at_line_start = start >= split && (start == 0 || tail[..start].ends_with('\n'));
            // A reference the tail defines, the block's own or one before
            // it, changes text that a parse of the block alone reads, and
            // a LaTeX delimiter before it may pair with one in it.
            let before = &tail[split.min(start)..start];
            if !at_line_start
                || !parsed.definitions.is_empty()
                || before.contains("\\(")
                || before.contains("\\[")
            {
                return None;
            }
            let kind = match last.block.kind {
                MarkdownBlockKind::Paragraph => OpenKind::Paragraph,
                MarkdownBlockKind::Table => OpenKind::Table,
                MarkdownBlockKind::List => {
                    let (ordered, marker) = list_marker(&tail[start..])?;
                    OpenKind::List { ordered, marker }
                }
                _ => return None,
            };
            // The same block as before keeps what it fixed, which no later
            // text changes.
            let kept = previous
                .filter(|previous| {
                    previous.start == start
                        && previous.kind == kind
                        && self.tail_blocks.last().is_some_and(|shown| {
                            shown.events.get(..previous.fixed_events)
                                == last.block.events.get(..previous.fixed_events)
                        })
                })
                .unwrap_or(OpenBlock {
                    start,
                    kind,
                    fixed: 0,
                    fixed_events: 0,
                    retry_at: 1,
                });
            Some(OpenBlock {
                start: start - split,
                ..kept
            })
        });
        self.stable_reference_dependencies.extend(
            parsed
                .blocks
                .iter()
                .filter(|block| block.range.end <= split)
                .flat_map(|block| block.reference_dependencies.iter().cloned()),
        );
        self.stable_blocks.extend(
            parsed
                .blocks
                .iter()
                .filter(|block| block.range.end <= split)
                .map(|block| block.block.clone()),
        );
        self.tail_blocks = parsed
            .blocks
            .into_iter()
            .filter(|block| block.range.start >= split)
            .map(|block| block.block)
            .collect();
        for definition in parsed.definitions {
            if definition.span.end <= split {
                self.stable_reference_definitions
                    .entry(definition.label)
                    .or_insert(definition.definition);
            }
        }
        self.stable_prefix_len += split;
    }

    /// The settled blocks: no text that follows can change them.
    pub fn stable_blocks(&self) -> &[MarkdownBlock] {
        &self.stable_blocks
    }

    /// The blocks after the stable prefix, which text that follows may still
    /// change unless the document is finished.
    pub fn tail_blocks(&self) -> &[MarkdownBlock] {
        &self.tail_blocks
    }

    /// Whether no more text follows.
    pub const fn is_finished(&self) -> bool {
        self.finished
    }
}

/// Where the settled blocks end in `source`: before the last block, and
/// before every block that runs straight into the one after it. A block
/// settles only once a blank line separates it from what follows, because
/// until then the next line may still belong to it: a table's first body
/// row, half streamed as `|`, parses as a paragraph of its own and would
/// otherwise settle the table without its rows. The split falls at the
/// start of that block's line, so its indentation stays with it.
fn settled_split(source: &str, blocks: &[ParsedBlock]) -> usize {
    let Some(last) = blocks.last() else {
        return 0;
    };
    let mut split = last.range.start;
    for block in blocks.iter().rev().skip(1) {
        let between = &source[block.range.end..split];
        let separated = between.contains('\n') || source[block.range.clone()].ends_with("\n\n");
        if separated {
            break;
        }
        split = block.range.start;
    }
    // Keep the indentation before the first open block in the tail: an
    // indented fence strips as much from its code lines, so parsing the tail
    // from the fence itself would read different code than the whole
    // document does.
    let line_start = source[..split].rfind('\n').map_or(0, |index| index + 1);
    let settled_end = blocks
        .iter()
        .map(|block| block.range.end)
        .filter(|end| *end <= split)
        .max()
        .unwrap_or(0);
    line_start.max(settled_end)
}

/// The open tail's last block while it is a paragraph, a list, or a table,
/// and how much of it no later text can change: its first `fixed` bytes,
/// whole lines, whose events are the block's first `fixed_events`. The
/// text after them parses on its own and joins those events
/// ([`MarkdownDocument::extend_open_block`]).
#[derive(Clone, Debug)]
struct OpenBlock {
    /// Where the block starts in the open tail.
    start: usize,
    kind: OpenKind,
    fixed: usize,
    fixed_events: usize,
    /// How many bytes after `fixed` the block must hold whole before
    /// fixing more is tried again.
    retry_at: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OpenKind {
    Paragraph,
    /// A list whose items start their lines with this marker: a bullet's
    /// character, or an ordered list's delimiter after its number.
    List {
        ordered: bool,
        marker: u8,
    },
    Table,
}

/// The list marker `line` starts with, followed by a space or a tab:
/// whether it is ordered, and its bullet or delimiter.
fn list_marker(line: &str) -> Option<(bool, u8)> {
    let bytes = line.as_bytes();
    let (ordered, at) = match bytes.first()? {
        b'-' | b'+' | b'*' => (false, 0),
        b'0'..=b'9' => {
            let digits = bytes
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if digits > 9 {
                return None;
            }
            (true, digits)
        }
        _ => return None,
    };
    let marker = *bytes.get(at)?;
    if ordered && !matches!(marker, b'.' | b')') {
        return None;
    }
    matches!(bytes.get(at + 1), Some(b' ' | b'\t')).then_some((ordered, marker))
}

/// A table's header and delimiter rows: its first two lines.
fn table_head(table: &str) -> &str {
    let mut lines = table.match_indices('\n');
    lines.nth(1).map_or(table, |(at, _)| &table[..=at])
}

/// Whether `text`, lines that follow fixed lines of an open block of
/// `kind`, can join them as a parse of it alone says. A paragraph's next
/// line must not be one a parse alone reads differently from a line that
/// follows paragraph text: a setext underline (`===`, `---`) or a table's
/// delimiter row. A list must stay tight: a blank line would turn every
/// item loose.
fn joins_alone(kind: OpenKind, text: &str) -> bool {
    match kind {
        OpenKind::Paragraph => {
            let first = text.split('\n').next().unwrap_or_default();
            !first
                .chars()
                .all(|character| matches!(character, '=' | '-' | '|' | ':' | ' ' | '\t'))
        }
        OpenKind::List { .. } => !has_blank_line(text),
        OpenKind::Table => true,
    }
}

/// Whether `text` holds a blank line, which ends a paragraph or a table,
/// and makes a list loose.
fn has_blank_line(text: &str) -> bool {
    text.split_inclusive('\n')
        .any(|line| line.trim().is_empty())
}

/// `text` parsed on its own, when it is one block of `kind` and defines no
/// reference: the block's events and where it ends in `text`.
fn parse_alone(
    text: &str,
    kind: OpenKind,
    footnotes: &BTreeSet<String>,
) -> Option<(Vec<Event<'static>>, usize)> {
    let parsed = parse_document(text, footnotes);
    let [block] = <[ParsedBlock; 1]>::try_from(parsed.blocks).ok()?;
    if !parsed.definitions.is_empty() {
        return None;
    }
    let same = match (kind, block.block.kind) {
        (OpenKind::Paragraph, MarkdownBlockKind::Paragraph)
        | (OpenKind::Table, MarkdownBlockKind::Table) => true,
        (OpenKind::List { ordered, .. }, MarkdownBlockKind::List) => matches!(
            block.block.events.first(),
            Some(Event::Start(Tag::List(start))) if start.is_some() == ordered
        ),
        _ => false,
    };
    same.then_some((block.block.events, block.range.end))
}

/// The events of a block of `kind` parsed alone that join the fixed ones
/// before them: a paragraph's text, a list's items, a table's body rows.
fn inner_events<'a>(kind: OpenKind, events: &'a [Event<'static>]) -> Option<&'a [Event<'static>]> {
    let inner = events.get(1..events.len().checked_sub(1)?)?;
    match kind {
        OpenKind::Paragraph | OpenKind::List { .. } => Some(inner),
        OpenKind::Table => {
            let head_end = inner
                .iter()
                .position(|event| matches!(event, Event::End(TagEnd::TableHead)))?;
            Some(&inner[head_end + 1..])
        }
    }
}

/// Whether paragraph text parsed into `events` leaves nothing open that a
/// later line could close: no emphasis, strikethrough, code, link, raw
/// HTML or math delimiter left as text.
fn closed_inline(events: &[Event<'static>]) -> bool {
    events.iter().all(|event| match event {
        Event::Text(text) => !text.contains(['*', '_', '~', '`', '[', ']', '<', '$']),
        _ => true,
    })
}

/// How many of a block's events, `shown`, are fixed once `open` fixes
/// `mid` too, parsed alone into `events`: `None` unless the block shows
/// those very events for it, and, for a paragraph, unless no later line
/// can change them.
fn fixed_count(
    open: &OpenBlock,
    mid: &str,
    events: &[Event<'static>],
    shown: &[Event<'static>],
) -> Option<usize> {
    let new = if open.fixed_events == 0 {
        // The block's first lines: all their events but its end.
        events.get(..events.len().checked_sub(1)?)?
    } else {
        inner_events(open.kind, events)?
    };
    let joiner = usize::from(open.kind == OpenKind::Paragraph && open.fixed_events > 0);
    if open.kind == OpenKind::Paragraph {
        // A backslash ending the last line breaks it only once a line
        // follows.
        let last_line = mid.strip_suffix('\n')?.rsplit('\n').next()?;
        if last_line.trim_end().ends_with('\\') || !closed_inline(new) {
            return None;
        }
    }
    let shown = shown.get(open.fixed_events..)?;
    let same = shown.len() > joiner + new.len()
        && (joiner == 0 || matches!(shown[0], Event::HardBreak))
        && shown[joiner..joiner + new.len()] == *new;
    same.then_some(open.fixed_events + joiner + new.len())
}

/// The options the engine reads attach tags with too, so both see the
/// same HTML.
fn markdown_options() -> Options {
    cookie_agent_protocol::markdown_options()
}

struct ParsedBlock {
    block: MarkdownBlock,
    range: std::ops::Range<usize>,
    reference_dependencies: BTreeSet<String>,
}

struct ParsedDocument {
    blocks: Vec<ParsedBlock>,
    definitions: Vec<ParsedReferenceDefinition>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ReferenceDefinition {
    destination: String,
    title: Option<String>,
}

struct ParsedReferenceDefinition {
    label: String,
    definition: ReferenceDefinition,
    span: std::ops::Range<usize>,
}

/// Every newline in a paragraph renders as a line break, as the text's
/// author (a person or a model) wrote it, rather than joining with a space
/// as CommonMark does; blank lines still end a paragraph, however many.
/// LaTeX's `\(…\)` and `\[…\]` read as math, as `$…$` and `$$…$$` do; every
/// offset still counts in `source` as written. Each block's events are then
/// refined as [`refine_events`] tells; `footnotes` are the labels, normalized,
/// of footnotes defined before `source`.
fn parse_document(source: &str, footnotes: &BTreeSet<String>) -> ParsedDocument {
    let math = cookie_agent_protocol::markdown_math::MathDelimiters::rewrite(source);
    let parsed_text = math.as_ref().map_or(
        source,
        cookie_agent_protocol::markdown_math::MathDelimiters::text,
    );
    let written = |range: std::ops::Range<usize>| match &math {
        Some(math) => math.original_range(range),
        None => range,
    };
    let (definitions, events, broken_references) = {
        let mut broken_references = Vec::new();
        let mut broken_link_callback = |broken: BrokenLink<'_>| {
            broken_references.push((
                written(broken.span),
                normalize_reference_label(broken.reference.as_ref()),
            ));
            None
        };
        let parser = Parser::new_with_broken_link_callback(
            parsed_text,
            markdown_options(),
            Some(&mut broken_link_callback),
        );
        let definitions = parser
            .reference_definitions()
            .iter()
            .map(|(label, definition)| ParsedReferenceDefinition {
                label: normalize_reference_label(label),
                definition: ReferenceDefinition {
                    destination: definition.dest.to_string(),
                    title: definition.title.as_ref().map(ToString::to_string),
                },
                span: written(definition.span.clone()),
            })
            .collect::<Vec<_>>();
        let events = parser
            .into_offset_iter()
            .map(|(event, range)| (event, written(range)))
            .collect::<Vec<_>>();
        (definitions, events, broken_references)
    };
    let mut blocks = Vec::new();
    let mut current = Vec::new();
    let mut current_kind = MarkdownBlockKind::Other;
    let mut current_start = 0;
    let mut depth = 0usize;

    for (event, range) in events {
        if depth == 0 && current.is_empty() {
            current_start = range.start;
            current_kind = block_kind(&event);
        }
        let current_end = range.end;
        match &event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
        current.push(match event {
            Event::SoftBreak => Event::HardBreak,
            event => event.into_static(),
        });
        if depth == 0 {
            let range = current_start..current_end;
            blocks.push(ParsedBlock {
                block: MarkdownBlock {
                    kind: current_kind,
                    events: refine_events(std::mem::take(&mut current), footnotes),
                    source: Arc::from(&source[range.clone()]),
                    content_hash: foldhash::fast::FixedState::default()
                        .hash_one(&source[range.clone()]),
                    content_len: range.len(),
                    renderer_cache: RendererCache::default(),
                },
                range,
                reference_dependencies: BTreeSet::new(),
            });
        }
    }
    for block in &mut blocks {
        for event in &block.block.events {
            let Event::Start(Tag::Link { link_type, id, .. } | Tag::Image { link_type, id, .. }) =
                event
            else {
                continue;
            };
            if matches!(
                link_type,
                LinkType::Reference
                    | LinkType::ReferenceUnknown
                    | LinkType::Collapsed
                    | LinkType::CollapsedUnknown
                    | LinkType::Shortcut
                    | LinkType::ShortcutUnknown
            ) {
                block
                    .reference_dependencies
                    .insert(normalize_reference_label(id.as_ref()));
            }
        }
        block.reference_dependencies.extend(
            broken_references
                .iter()
                .filter(|(span, _)| span.start >= block.range.start && span.end <= block.range.end)
                .map(|(_, label)| label.clone()),
        );
        // A footnote reference reads as text until its definition is
        // parsed with it: depending on the label reparses the block once a
        // later definition arrives.
        block.reference_dependencies.extend(
            footnote_labels(&source[block.range.clone()])
                .map(|label| format!("^{}", normalize_reference_label(label))),
        );
    }
    let mut definitions = definitions;
    definitions.extend(blocks.iter().filter_map(|block| {
        let Some(Event::Start(Tag::FootnoteDefinition(label))) = block.block.events.first() else {
            return None;
        };
        Some(ParsedReferenceDefinition {
            label: format!("^{}", normalize_reference_label(label)),
            definition: ReferenceDefinition {
                destination: String::new(),
                title: None,
            },
            span: block.range.clone(),
        })
    }));
    ParsedDocument {
        blocks,
        definitions,
    }
}

/// The labels of what reads as footnote references (`[^label]`) in `text`,
/// definitions' own included.
fn footnote_labels(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices("[^")
        .filter_map(|(at, _)| footnote_label_at(&text[at..]))
}

/// The label of the footnote reference `text` starts with, if it does.
fn footnote_label_at(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("[^")?;
    let end = rest.find([']', '[', '\n'])?;
    (end > 0 && rest[end..].starts_with(']') && !rest[..end].contains(char::is_whitespace))
        .then(|| &rest[..end])
}

/// A block's events as both clients show them, refined where the parse
/// leaves to each renderer what they should agree on:
///
/// - a plain `http://` or `https://` URL in text, outside code and links,
///   is a link ([`find_urls`]), as GitHub shows one;
/// - a `<br>` tag is a line break, so a table cell can hold several lines;
/// - an HTML block of nothing but `<details>`, `<summary>` and `<br>` tags
///   shows its summary in bold and its text, the tags left out;
/// - a footnote reference (`[^label]`) to one of `footnotes`, defined
///   before the text this parse saw, reads as one.
///
/// Math, inline code, code blocks and other raw HTML are left as they are.
fn refine_events(events: Vec<Event<'static>>, footnotes: &BTreeSet<String>) -> Vec<Event<'static>> {
    if let Some(details) = details_block(&events) {
        return details;
    }
    let mut refined = Vec::with_capacity(events.len());
    let mut code = 0usize;
    let mut links = 0usize;
    let mut text = String::new();
    let flush = |refined: &mut Vec<Event<'static>>, text: &mut String| {
        if !text.is_empty() {
            push_refined_text(refined, std::mem::take(text), footnotes);
        }
    };
    for event in events {
        match event {
            Event::Text(piece) if code == 0 && links == 0 => text.push_str(&piece),
            Event::InlineHtml(html) if is_line_break_tag(&html) => {
                flush(&mut refined, &mut text);
                refined.push(Event::HardBreak);
            }
            event => {
                flush(&mut refined, &mut text);
                match &event {
                    Event::Start(Tag::CodeBlock(_)) => code += 1,
                    Event::End(TagEnd::CodeBlock) => code = code.saturating_sub(1),
                    Event::Start(Tag::Link { .. } | Tag::Image { .. }) => links += 1,
                    Event::End(TagEnd::Link | TagEnd::Image) => links = links.saturating_sub(1),
                    _ => {}
                }
                refined.push(event);
            }
        }
    }
    flush(&mut refined, &mut text);
    refined
}

/// `text` as events: its URLs links, its references to `footnotes`
/// footnote references.
fn push_refined_text(
    refined: &mut Vec<Event<'static>>,
    text: String,
    footnotes: &BTreeSet<String>,
) {
    let mut pieces = find_urls(&text)
        .into_iter()
        .map(|range| (range, None))
        .collect::<Vec<_>>();
    if !footnotes.is_empty() {
        pieces.extend(text.match_indices("[^").filter_map(|(at, _)| {
            let label = footnote_label_at(&text[at..])?;
            footnotes
                .contains(&normalize_reference_label(label))
                .then(|| (at..at + label.len() + 3, Some(label.to_owned())))
        }));
        pieces.sort_by_key(|(range, _)| range.start);
    }
    if pieces.is_empty() {
        refined.push(Event::Text(CowStr::from(text)));
        return;
    }
    let mut at = 0;
    for (range, footnote) in pieces {
        if range.start < at {
            continue;
        }
        if range.start > at {
            refined.push(Event::Text(CowStr::from(text[at..range.start].to_owned())));
        }
        let piece = &text[range.clone()];
        match footnote {
            Some(label) => refined.push(Event::FootnoteReference(CowStr::from(label))),
            None => refined.extend([
                Event::Start(Tag::Link {
                    link_type: LinkType::Autolink,
                    dest_url: CowStr::from(piece.to_owned()),
                    title: CowStr::from(""),
                    id: CowStr::from(""),
                }),
                Event::Text(CowStr::from(piece.to_owned())),
                Event::End(TagEnd::Link),
            ]),
        }
        at = range.end;
    }
    if at < text.len() {
        refined.push(Event::Text(CowStr::from(text[at..].to_owned())));
    }
}

/// The byte ranges of the plain `http://` and `https://` URLs in `text`:
/// each starts its word and runs to whitespace or a `<`, `>`, `"` or
/// backtick, less trailing punctuation and closing brackets it does not
/// open. Full-width punctuation, as CJK text puts after a URL, ends one too.
#[must_use]
pub fn find_urls(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut urls = Vec::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find("http") {
        let start = from + offset;
        let rest = &text[start..];
        let scheme = if rest.starts_with("https://") {
            8
        } else if rest.starts_with("http://") {
            7
        } else {
            from = start + 4;
            continue;
        };
        let joined = text[..start].chars().next_back().is_some_and(|before| {
            before.is_alphanumeric() || matches!(before, '/' | '_' | '-' | '.' | '@')
        });
        let length = rest
            .find(|character: char| {
                character.is_whitespace()
                    || matches!(character, '<' | '>' | '"' | '`')
                    || matches!(u32::from(character), 0x3000..=0x303F | 0xFF00..=0xFFEF)
            })
            .unwrap_or(rest.len());
        let mut url = &rest[..length];
        while let Some(last) = url.chars().next_back() {
            let unopened = |open: char, close: char| {
                last == close && url.matches(close).count() > url.matches(open).count()
            };
            if matches!(
                last,
                '.' | ',' | ':' | ';' | '!' | '?' | '\'' | '*' | '_' | '~'
            ) || unopened('(', ')')
                || unopened('[', ']')
                || unopened('{', '}')
            {
                url = &url[..url.len() - last.len_utf8()];
            } else {
                break;
            }
        }
        if !joined && url.len() > scheme {
            urls.push(start..start + url.len());
        }
        from = start + url.len().max(scheme);
    }
    urls
}

/// Whether inline HTML is a `<br>` tag, as `<br>`, `<br/>` or `<br />`.
fn is_line_break_tag(html: &str) -> bool {
    let Some(inner) = html
        .trim()
        .strip_prefix('<')
        .and_then(|html| html.strip_suffix('>'))
    else {
        return false;
    };
    inner
        .trim_end_matches('/')
        .trim_end()
        .eq_ignore_ascii_case("br")
}

/// An HTML block of nothing but `<details>`, `<summary>` and `<br>` tags
/// and text, as a paragraph: the summary in bold, each line of text on its
/// own line, the tags left out. `None` for any other block.
fn details_block(events: &[Event<'static>]) -> Option<Vec<Event<'static>>> {
    let [
        Event::Start(Tag::HtmlBlock),
        inner @ ..,
        Event::End(TagEnd::HtmlBlock),
    ] = events
    else {
        return None;
    };
    let mut html = String::new();
    for event in inner {
        let Event::Html(piece) = event else {
            return None;
        };
        html.push_str(piece);
    }
    // Each line, and whether it is the summary's.
    let mut lines: Vec<(bool, String)> = Vec::new();
    let mut line = (false, String::new());
    let end_line = |lines: &mut Vec<(bool, String)>, line: &mut (bool, String)| {
        if !line.1.is_empty() {
            lines.push((line.0, std::mem::take(&mut line.1)));
        }
    };
    let push_text = |lines: &mut Vec<(bool, String)>, line: &mut (bool, String), text: &str| {
        for (index, piece) in text.split('\n').enumerate() {
            if index > 0 {
                end_line(lines, line);
            }
            let piece = piece.trim();
            if !piece.is_empty() {
                if !line.1.is_empty() {
                    line.1.push(' ');
                }
                line.1.push_str(piece);
            }
        }
    };
    let mut details = false;
    let mut rest = html.as_str();
    while let Some(open) = rest.find('<') {
        push_text(&mut lines, &mut line, &rest[..open]);
        let close = rest[open..].find('>')? + open;
        let tag = rest[open + 1..close].trim();
        let (closing, tag) = tag
            .strip_prefix('/')
            .map_or((false, tag), |tag| (true, tag.trim_start()));
        let name = tag
            .split(|character: char| character.is_whitespace() || character == '/')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        end_line(&mut lines, &mut line);
        match name.as_str() {
            "details" => details = true,
            "summary" => {
                details = true;
                line.0 = !closing;
            }
            "br" => {}
            _ => return None,
        }
        rest = &rest[close + 1..];
    }
    push_text(&mut lines, &mut line, rest);
    end_line(&mut lines, &mut line);
    if !details {
        return None;
    }
    let mut events = Vec::new();
    for (bold, line) in lines.into_iter().filter(|(_, line)| !line.is_empty()) {
        if !events.is_empty() {
            events.push(Event::HardBreak);
        }
        if bold {
            events.push(Event::Start(Tag::Strong));
        }
        events.push(Event::Text(CowStr::from(line)));
        if bold {
            events.push(Event::End(TagEnd::Strong));
        }
    }
    if !events.is_empty() {
        events.insert(0, Event::Start(Tag::Paragraph));
        events.push(Event::End(TagEnd::Paragraph));
    }
    Some(events)
}

fn normalize_reference_label(label: &str) -> String {
    label
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn block_kind(event: &Event<'_>) -> MarkdownBlockKind {
    match event {
        Event::Start(Tag::Paragraph) => MarkdownBlockKind::Paragraph,
        Event::Start(Tag::Heading { .. }) => MarkdownBlockKind::Heading,
        Event::Start(Tag::BlockQuote(_)) => MarkdownBlockKind::Quote,
        Event::Start(Tag::CodeBlock(_)) => MarkdownBlockKind::Code,
        Event::Start(Tag::List(_)) => MarkdownBlockKind::List,
        Event::Start(Tag::Table(_)) => MarkdownBlockKind::Table,
        Event::Start(Tag::HtmlBlock) | Event::Html(_) => MarkdownBlockKind::Html,
        Event::Rule => MarkdownBlockKind::ThematicBreak,
        _ => MarkdownBlockKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::{Event, MarkdownBlock, MarkdownBlockKind, MarkdownDocument, Tag, TagEnd};

    #[test]
    fn streamed_text_settles_blocks_and_keeps_the_open_tail_apart() {
        let mut document = MarkdownDocument::new("# Title\n\nfirst".to_owned());
        assert_eq!(document.stable_blocks().len(), 1);
        assert_eq!(
            document.stable_blocks()[0].kind(),
            MarkdownBlockKind::Heading
        );
        assert_eq!(document.tail_blocks().len(), 1);
        document.append(" paragraph\n\n```rust\nfn a() {}\n```\n");
        assert_eq!(
            document
                .blocks()
                .map(super::MarkdownBlock::kind)
                .collect::<Vec<_>>(),
            [
                MarkdownBlockKind::Heading,
                MarkdownBlockKind::Paragraph,
                MarkdownBlockKind::Code,
            ]
        );
        assert!(!document.is_finished());
        assert!(document.clone().finished().is_finished());
    }

    /// Streaming a table one character or one small chunk at a time ends
    /// with the blocks a whole parse gives: no row settles as a paragraph
    /// of its own while the table is still open.
    #[test]
    fn streamed_tables_keep_every_row() {
        let samples = [
            "Here is a table:\n\n| Name | Value |\n|------|-------|\n| a | 1 |\n| b | 2 |\n\nDone.\n",
            "Here is a table:\n| Name | Value |\n|------|-------|\n| a | 1 |\n| b | 2 |\n\nDone.\n",
            "Intro\n\nName | Value\n--- | ---\na | 1\nb | 2\n\nDone.\n",
            "| Name | Value |\n| :--- | ---: |\n| `x` | **1** |\n| - item | 2 |\n",
            "1. Step\n\n| A | B |\n|---|---|\n| 1 | 2 |\n",
            "# Heading\n| A | B |\n| - | - |\n| 1 | 2 |\n- after\n",
        ];
        let blocks = |document: &MarkdownDocument| {
            document
                .blocks()
                .map(|block| (block.kind(), block.source().to_string()))
                .collect::<Vec<_>>()
        };
        for sample in samples {
            let whole = blocks(&MarkdownDocument::new(sample.to_owned()));
            for chunk in [1, 2, 3, 7] {
                let mut streamed = MarkdownDocument::default();
                let characters = sample.chars().collect::<Vec<_>>();
                for piece in characters.chunks(chunk) {
                    streamed.append(&piece.iter().collect::<String>());
                }
                assert_eq!(blocks(&streamed), whole, "{sample:?} in chunks of {chunk}");
            }
        }
    }

    /// A fenced code block streamed in pieces, through every way its lines
    /// can end or close the fence, ends each step with the blocks and events
    /// a whole parse gives — and a long open block extends without parsing
    /// its code again.
    #[test]
    fn streamed_code_blocks_match_a_whole_parse() {
        let samples = [
            "```rust\nfn a() {}\n\tlet b = 1;\n\n  c\n```\nafter\n",
            "Intro\n\n```\na\n``\n`x`\n ```\nb\n",
            "~~~~ py\n~~~\nx = 1\n~~~~\n\n```\nopen",
            "```\nline\r\nnext\r\n```\n",
            "```\na\u{0}b\n    ```\n",
            "```\n```\n```\nsecond\n",
            "- item\n\n  ```\n  code\n  ```\n",
            " ```\n code\n  two\n```\n",
            "  ~~~ py\n  x = 1\n    y = 2\nz\n  ~~~\nafter\n",
            "   ```\nindented fence\n   ```\n",
            "   ```rust\n   let a = 1;\n      let b = 2;\n",
            "Intro\n\n ```\n code\n ```\n\n   ~~~\n   open\n",
            "# Title\n  ```\n  after a heading\n  ```\n  para\n",
            "para\n\n   ```\n   x\n\n   ```\n\n  ```\n  y\n",
        ];
        let blocks = |document: &MarkdownDocument| {
            document
                .blocks()
                .map(|block| {
                    (
                        block.kind(),
                        block.source().to_string(),
                        block.content_hash(),
                        block.content_len(),
                        block.events().to_vec(),
                    )
                })
                .collect::<Vec<_>>()
        };
        for sample in samples {
            for chunk in [1, 2, 3, 5, 11] {
                let mut streamed = MarkdownDocument::default();
                let mut source = String::new();
                let characters = sample.chars().collect::<Vec<_>>();
                for piece in characters.chunks(chunk) {
                    let piece = piece.iter().collect::<String>();
                    source.push_str(&piece);
                    streamed.append(&piece);
                    assert_eq!(
                        blocks(&streamed),
                        blocks(&MarkdownDocument::new(source.clone())),
                        "{source:?} in chunks of {chunk}"
                    );
                }
            }
        }

        let mut document = MarkdownDocument::new("Intro\n\n```rust\n".to_owned());
        let parsed = document.parsed_bytes();
        for line in 0..2_000 {
            document.append(&format!("let value_{line} = {line};\n"));
        }
        let code = &document.tail_blocks()[0];
        assert_eq!(code.kind(), MarkdownBlockKind::Code);
        assert!(code.source().ends_with("let value_1999 = 1999;\n"));
        assert!(document.parsed_bytes() - parsed < 2 * code.content_len() as u64);
    }

    /// Math between `$` or LaTeX delimiters, streamed in pieces, ends each
    /// step with the blocks and events a whole parse gives; a block's source
    /// is the text as written, its events read LaTeX delimiters as math.
    #[test]
    fn streamed_math_matches_a_whole_parse() {
        let samples = [
            "Euler: \\( e^{i\\pi} + 1 = 0 \\) holds.\n\nAnd\n\\[\n\\int_0^1 x\\,dx = \\tfrac12\n\\]\nafter\n",
            "Cost $5 and $10, but $a+b$ is math.\n\n$$\nx^2\n$$\n",
            "- item \\(x\\)\n- `\\(code\\)`\n\n> quote \\[y\\]\n",
            "\\(open but\n\nnever closed\\)\n",
        ];
        let blocks = |document: &MarkdownDocument| {
            document
                .blocks()
                .map(|block| {
                    (
                        block.kind(),
                        block.source().to_string(),
                        block.events().to_vec(),
                    )
                })
                .collect::<Vec<_>>()
        };
        for sample in samples {
            for chunk in [1, 2, 3, 7] {
                let mut streamed = MarkdownDocument::default();
                let mut source = String::new();
                for piece in sample.chars().collect::<Vec<_>>().chunks(chunk) {
                    let piece = piece.iter().collect::<String>();
                    source.push_str(&piece);
                    streamed.append(&piece);
                    assert_eq!(
                        blocks(&streamed),
                        blocks(&MarkdownDocument::new(source.clone())),
                        "{source:?} in chunks of {chunk}"
                    );
                }
            }
        }

        let document = MarkdownDocument::new(samples[0].to_owned()).finished();
        let math = document
            .blocks()
            .flat_map(MarkdownBlock::events)
            .filter_map(|event| match event {
                Event::InlineMath(math) => Some(("inline", math.trim().to_owned())),
                Event::DisplayMath(math) => Some(("display", math.trim().to_owned())),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            math,
            [
                ("inline", "e^{i\\pi} + 1 = 0".to_owned()),
                ("display", "\\int_0^1 x\\,dx = \\tfrac12".to_owned()),
            ]
        );
        let sources = document
            .blocks()
            .map(|block| block.source().to_string())
            .collect::<String>();
        assert!(sources.contains("\\( e^{i\\pi} + 1 = 0 \\)"), "{sources}");
        assert!(sources.contains("\\[\n\\int"), "{sources}");
    }

    /// A long paragraph, list or table streamed in pieces ends each step
    /// with the blocks and events a whole parse gives, through every way a
    /// later line can change the lines before it: a setext underline, a
    /// table's delimiter row, inline markup across lines, a blank line that
    /// makes a list loose, another marker, a reference defined later.
    #[test]
    fn streamed_long_blocks_match_a_whole_parse() {
        let samples = [
            "| A | B |\n|---|:-:|\n| `x \\| y` | **1** |\n| https://a.example | 2 |\n| c | \\(x\\) |\n| d \\( | e |\n| f | g \\) |\n\nDone.\n",
            "Intro\n| A | B |\n| - | - |\n| 1 | 2 |\n| 3 | 4 |\n- after\n> quote\n",
            "| A |\n|---|\n| [a] |\n| b |\n\n[a]: https://a.example\n",
            "| A |\n|---|\n| a[^1] |\n| b |\n\n[^1]: Note.\n",
            "one\ntwo\nthree\n===\nafter\n",
            "one\ntwo\nthree\n--\n",
            "one\ntwo\n| a | b |\n|---|---|\n| 1 | 2 |\n",
            "one *a\nb* two\nthree `x\ny` four\n[link\ntext](https://l.example) and <span\nid=x> five\n$a\nb$ six\n",
            "one\\\ntwo  \nthree \nfour\n  five\n2) six\n    seven\n```\ncode\n```\n",
            "a * b\nc\nd _e\nf_ g\nh\n",
            "one\ntwo \\(x\nthree\\) four\nfive\n",
            "Lead [a] here\nmore\n\n[a]: https://a.example\n",
            "- a\n- b *x\n- c* y\n- d\n",
            "- a\n- b\n\n- c\n- d\n",
            "- a\n+ b\n- c\n- d\n",
            "1. a\n2. b\n3) c\n4) d\n",
            "* a\n* b\n* * *\n* c\n",
            "- a\n  - nested\n- b\n  continued\nlazy\n- c\n",
            "- [ ] task\n- [x] done\n- plain\n",
            "- a\n- ```\n  code\n- b\n- c\n",
            "1. a\n2. b\n10. c\n11. d\n",
            "- a [x]\n- b\n- [x]: https://x.example\n- c [x]\n",
            "- a\n- b \\(x\n- c\\)\n- d\n",
            "Intro:\n- a\n- b\n- c\n",
            "# Title\npara one\npara two\npara three\n",
        ];
        let blocks = |document: &MarkdownDocument| {
            document
                .blocks()
                .map(|block| {
                    (
                        block.kind(),
                        block.source().to_string(),
                        block.content_hash(),
                        block.content_len(),
                        block.events().to_vec(),
                    )
                })
                .collect::<Vec<_>>()
        };
        for sample in samples {
            for chunk in [1, 2, 3, 5, 11] {
                let mut streamed = MarkdownDocument::default();
                let mut source = String::new();
                for piece in sample.chars().collect::<Vec<_>>().chunks(chunk) {
                    let piece = piece.iter().collect::<String>();
                    source.push_str(&piece);
                    streamed.append(&piece);
                    assert_eq!(
                        blocks(&streamed),
                        blocks(&MarkdownDocument::new(source.clone())),
                        "{source:?} in chunks of {chunk}"
                    );
                }
            }
        }
    }

    /// Streaming a long table, list or paragraph parses each line about
    /// once: twice the lines cost about twice the parsing, not four times.
    #[test]
    fn a_long_streamed_block_parses_in_linear_time() {
        let parsed = |lines: usize, line: &dyn Fn(usize) -> String| {
            let mut document = MarkdownDocument::new("Intro\n\n".to_owned());
            let before = document.parsed_bytes();
            for index in 0..lines {
                for piece in line(index).as_bytes().chunks(8) {
                    document.append(std::str::from_utf8(piece).unwrap());
                }
            }
            assert_eq!(document.tail_blocks().len(), 1);
            document.parsed_bytes() - before
        };
        let table = |index: usize| {
            if index == 0 {
                "| Name | Value | Note |\n|---|---:|---|\n".to_owned()
            } else {
                format!("| row {index} | {index} | **bold** `code` |\n")
            }
        };
        let list = |index: usize| format!("- item {index} with **bold** and `code`\n");
        let paragraph = |index: usize| format!("Line {index} has **bold** and `code` text.\n");
        for line in [&table as &dyn Fn(usize) -> String, &list, &paragraph] {
            let (short, long) = (parsed(200, line), parsed(400, line));
            assert!(long < short * 5 / 2, "{short} then {long}");
        }
    }

    fn link_targets(document: &MarkdownDocument) -> Vec<String> {
        document
            .blocks()
            .flat_map(MarkdownBlock::events)
            .filter_map(|event| match event {
                Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.to_string()),
                _ => None,
            })
            .collect()
    }

    /// A plain URL in text is a link, its trailing punctuation and an
    /// unopened bracket left out; one in code, math, raw HTML or a link
    /// already is not, nor is `http` inside a word.
    #[test]
    fn plain_urls_in_text_become_links() {
        let document = MarkdownDocument::new(
            "See https://example.com/a_b?x=1&y=2. Or (http://x.org/wiki/A_(b)), \
             not xhttps://no.pe, `https://code.example`, $https://math$.\n\n\
             ```\nhttps://block.example\n```\n\n\
             [text](https://linked.example) <https://auto.example> \
             <span>https://html.example</span>\n\n\
             | A |\n|---|\n| https://cell.example |\n\n\
             中文https://cjk.example。后面\n"
                .to_owned(),
        )
        .finished();
        assert_eq!(
            link_targets(&document),
            [
                "https://example.com/a_b?x=1&y=2",
                "http://x.org/wiki/A_(b)",
                "https://linked.example",
                "https://auto.example",
                "https://html.example",
                "https://cell.example",
            ]
        );
        assert_eq!(super::find_urls("http:// https://"), Vec::new());
        let found = super::find_urls("a https://b.c/d, e");
        assert_eq!(
            found
                .iter()
                .map(|url| (url.start, url.end))
                .collect::<Vec<_>>(),
            [(2, 15)]
        );
    }

    /// A `<br>` is a line break, so a table cell can hold several lines.
    #[test]
    fn a_br_tag_breaks_the_line() {
        let document =
            MarkdownDocument::new("| A |\n|---|\n| one<br>two<BR/>three<br />four |\n".to_owned())
                .finished();
        let events = document
            .blocks()
            .flat_map(MarkdownBlock::events)
            .collect::<Vec<_>>();
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, Event::HardBreak))
                .count(),
            3
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Event::InlineHtml(_)))
        );
    }

    /// A `<details>` block shows its summary in bold and its text, without
    /// the tags; other HTML stays as written.
    #[test]
    fn a_details_block_shows_its_summary_and_text() {
        let document = MarkdownDocument::new(
            "<details>\n<summary>More <b>info</b></summary>\n\nInside.\n\n</details>\n\n\
             <details open><summary>Title</summary>\nraw text\n</details>\n\n<div>kept</div>\n"
                .to_owned(),
        )
        .finished();
        let blocks = document.blocks().collect::<Vec<_>>();
        let text = |block: &MarkdownBlock| {
            block
                .events()
                .iter()
                .map(|event| match event {
                    Event::Text(text) | Event::Html(text) => text.to_string(),
                    Event::Start(Tag::Strong) => "**".to_owned(),
                    Event::End(TagEnd::Strong) => "**".to_owned(),
                    Event::HardBreak => "/".to_owned(),
                    _ => String::new(),
                })
                .collect::<String>()
        };
        let shown = blocks.iter().map(|block| text(block)).collect::<Vec<_>>();
        // `<b>` is not a details tag, so that block stays raw.
        assert!(shown[0].contains("<summary>"), "{shown:?}");
        assert_eq!(shown[1], "Inside.");
        assert_eq!(shown[2], "");
        assert_eq!(shown[3], "**Title**/raw text");
        assert!(shown[4].contains("<div>"), "{shown:?}");
    }

    /// Footnotes streamed in pieces end each step with the events a whole
    /// parse gives, whether the definition comes before or after the
    /// reference, with blocks settled in between.
    #[test]
    fn streamed_footnotes_match_a_whole_parse() {
        let samples = [
            "Claim one.[^1]\n\nMore text.\n\n[^1]: The source.\n",
            "[^note]: Defined first.\n\nThen used.[^note]\n\nAgain [^Note].\n",
            "Unknown [^x] stays text.\n\nDone.\n",
        ];
        let events = |document: &MarkdownDocument| {
            document
                .blocks()
                .map(|block| block.events().to_vec())
                .collect::<Vec<_>>()
        };
        for sample in samples {
            let whole = MarkdownDocument::new(sample.to_owned());
            for chunk in [1, 2, 5] {
                let mut streamed = MarkdownDocument::default();
                for piece in sample.chars().collect::<Vec<_>>().chunks(chunk) {
                    streamed.append(&piece.iter().collect::<String>());
                }
                assert_eq!(
                    events(&streamed),
                    events(&whole),
                    "{sample:?} in chunks of {chunk}"
                );
            }
        }
        let references = |sample: &str| {
            MarkdownDocument::new(sample.to_owned())
                .blocks()
                .flat_map(MarkdownBlock::events)
                .filter(|event| matches!(event, Event::FootnoteReference(_)))
                .count()
        };
        assert_eq!(references(samples[0]), 1);
        assert_eq!(references(samples[1]), 2);
        assert_eq!(references(samples[2]), 0);
    }

    #[test]
    fn a_newline_breaks_the_line_and_blank_lines_end_the_paragraph() {
        let document = MarkdownDocument::new("one\ntwo\n\n\n\nthree".to_owned()).finished();
        let blocks = document.blocks().collect::<Vec<_>>();
        assert_eq!(blocks.len(), 2);
        let breaks = |block: &MarkdownBlock| {
            block
                .events()
                .iter()
                .filter(|event| matches!(event, Event::HardBreak))
                .count()
        };
        assert_eq!(breaks(blocks[0]), 1);
        assert!(
            blocks[0]
                .events()
                .iter()
                .all(|event| !matches!(event, Event::SoftBreak))
        );
        assert_eq!(breaks(blocks[1]), 0);
    }

    #[test]
    fn clones_of_a_block_share_the_renderer_cache() {
        let document = MarkdownDocument::new("first\n\nsecond".to_owned());
        let block = document.stable_blocks()[0].clone();
        block
            .renderer_cache()
            .get_or_default::<Mutex<Vec<String>>>()
            .lock()
            .unwrap()
            .push("rendered".to_owned());
        let shared = document.stable_blocks()[0]
            .renderer_cache()
            .get_or_default::<Mutex<Vec<String>>>();
        assert_eq!(*shared.lock().unwrap(), ["rendered"]);
        // A renderer asking for another type gets a fresh, unshared value.
        let other = block.renderer_cache().get_or_default::<Mutex<u8>>();
        *other.lock().unwrap() = 7;
        assert_eq!(
            *block
                .renderer_cache()
                .get_or_default::<Mutex<u8>>()
                .lock()
                .unwrap(),
            0
        );
        assert!(Arc::ptr_eq(
            &shared,
            &block
                .renderer_cache()
                .get_or_default::<Mutex<Vec<String>>>()
        ));
    }
}
