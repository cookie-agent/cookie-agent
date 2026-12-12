//! Incremental Markdown parsing and direct ratatui span rendering.

use std::{
    any::TypeId,
    collections::{BTreeMap, HashMap},
    hash::BuildHasher,
    mem::{size_of, size_of_val},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering as AtomicOrdering},
    },
};

#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Tag, TagEnd};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use syntect::{
    easy::HighlightLines,
    highlighting::{FontStyle, HighlightState, Style as SyntectStyle, ThemeSet},
    parsing::{ParseState, SyntaxSet},
    util::LinesWithEndings,
};

pub use cookie_agent_client_state::markdown::{MarkdownBlock, MarkdownBlockKind, MarkdownDocument};

use crate::theme::{Theme, ThemeKey, ThemeKind};

/// How far displayed math stands in from the text around it.
const DISPLAY_MATH_INDENT: &str = "    ";
const HIGHLIGHT_CACHE_BUDGET_BYTES: usize = 8 * 1024 * 1024;
const HIGHLIGHT_CACHE_ENTRY_OVERHEAD_BYTES: usize = 256;
const HIGHLIGHT_CACHE_ALLOCATION_OVERHEAD_BYTES: usize = 16;

#[derive(Debug)]
struct HighlightCache {
    entries: HashMap<HighlightCacheKey, HighlightCacheEntry>,
    /// Entries by last use, oldest first, so eviction pops instead of
    /// scanning every entry.
    recency: BTreeMap<u64, HighlightCacheKey>,
    budget_bytes: usize,
    used_bytes: usize,
    generation: u64,
    theme: Option<ThemeKey>,
}

impl Default for HighlightCache {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            recency: BTreeMap::new(),
            budget_bytes: HIGHLIGHT_CACHE_BUDGET_BYTES,
            used_bytes: 0,
            generation: 0,
            theme: None,
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct HighlightCacheKey {
    content_hash: u64,
    code_len: usize,
    language: String,
    theme: ThemeKey,
    syntect_theme: &'static str,
}

#[derive(Debug)]
struct HighlightCacheEntry {
    source: Arc<str>,
    lines: Arc<[Line<'static>]>,
    bytes: usize,
    last_used: u64,
}

impl HighlightCache {
    fn set_theme(&mut self, theme: ThemeKey) {
        if self.theme.is_some_and(|current| current != theme) {
            self.entries = HashMap::new();
            self.recency = BTreeMap::new();
            self.used_bytes = 0;
        }
        self.theme = Some(theme);
    }

    fn get(&mut self, key: &HighlightCacheKey, source: &str) -> Option<Arc<[Line<'static>]>> {
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        let entry = self.entries.get_mut(key)?;
        // The hash narrows the lookup, while this exact comparison prevents a
        // same-length collision from reusing spans for different source text.
        if entry.source.as_ref() != source {
            return None;
        }
        if let Some(key) = self.recency.remove(&entry.last_used) {
            self.recency.insert(generation, key);
        }
        entry.last_used = generation;
        Some(entry.lines.clone())
    }

    fn insert(&mut self, key: HighlightCacheKey, source: &str, lines: Arc<[Line<'static>]>) {
        debug_assert!(self.used_bytes <= self.budget_bytes);
        self.generation = self.generation.wrapping_add(1);
        let bytes = highlight_entry_bytes(&key, source, &lines);
        // A single entry cannot displace enough data to fit, so return it to
        // the renderer without caching it.
        if bytes > self.budget_bytes {
            return;
        }
        if let Some(replaced) = self.entries.remove(&key) {
            self.recency.remove(&replaced.last_used);
            self.used_bytes = self.used_bytes.saturating_sub(replaced.bytes);
        }
        let available = self.budget_bytes - bytes;
        while self.used_bytes > available {
            let Some((_, oldest)) = self.recency.pop_first() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.bytes);
            }
            debug_assert!(self.used_bytes <= self.budget_bytes);
        }
        debug_assert!(self.used_bytes <= available);
        let entry = HighlightCacheEntry {
            source: Arc::from(source),
            lines,
            bytes,
            last_used: self.generation,
        };
        self.used_bytes += bytes;
        self.recency.insert(self.generation, key.clone());
        self.entries.insert(key, entry);
        debug_assert!(self.used_bytes <= self.budget_bytes);
    }
}

fn highlight_entry_bytes(key: &HighlightCacheKey, source: &str, lines: &[Line<'static>]) -> usize {
    size_of::<HighlightCacheKey>()
        + size_of::<HighlightCacheEntry>()
        + HIGHLIGHT_CACHE_ENTRY_OVERHEAD_BYTES
        + 3 * HIGHLIGHT_CACHE_ALLOCATION_OVERHEAD_BYTES
        + key.language.capacity()
        + source.len()
        + 2 * size_of::<usize>()
        + size_of_val(lines)
        + lines
            .iter()
            .map(|line| {
                size_of::<Span<'static>>() * line.spans.capacity()
                    + usize::from(!line.spans.is_empty())
                        * HIGHLIGHT_CACHE_ALLOCATION_OVERHEAD_BYTES
                    + line
                        .spans
                        .iter()
                        .map(|span| match &span.content {
                            std::borrow::Cow::Borrowed(content) => content.len(),
                            std::borrow::Cow::Owned(content) => {
                                content.capacity() + HIGHLIGHT_CACHE_ALLOCATION_OVERHEAD_BYTES
                            }
                        })
                        .sum::<usize>()
            })
            .sum::<usize>()
}

/// What the TUI derives from one settled block, kept in the block's
/// [`cookie_agent_client_state::markdown::RendererCache`].
#[derive(Debug, Default)]
pub(crate) struct BlockRenderCache {
    rendered: Mutex<Option<RenderedBlockCacheEntry>>,
    /// Width-independent highlighted code of this settled block, by code
    /// block ordinal, so a re-render at a new width never re-highlights —
    /// whatever the shared highlight cache has evicted meanwhile.
    highlights: Mutex<Vec<BlockHighlight>>,
    /// The layout asked for this block's code, rendered plain while it was
    /// out of view, to be highlighted on its next render.
    highlight_requested: AtomicBool,
}

fn block_cache(block: &MarkdownBlock) -> Arc<BlockRenderCache> {
    block.renderer_cache().get_or_default::<BlockRenderCache>()
}

/// A settled block whose code was rendered plain, highlighting deferred
/// until it comes into view (see [`render_markdown_blocks_width`]). Plain
/// and highlighted code wrap to the same rows, since highlighting only
/// styles the text, so upgrading a block never moves what follows it.
#[derive(Clone, Debug)]
pub(crate) struct DeferredHighlight(Arc<BlockRenderCache>);

impl DeferredHighlight {
    /// Highlight this block's code the next time it renders.
    pub(crate) fn request(&self) {
        self.0
            .highlight_requested
            .store(true, AtomicOrdering::Relaxed);
    }

    pub(crate) fn is_requested(&self) -> bool {
        self.0.highlight_requested.load(AtomicOrdering::Relaxed)
    }
}

#[derive(Clone, Debug)]
struct BlockHighlight {
    ordinal: usize,
    theme: ThemeKey,
    highlighter: u64,
    lines: Arc<[Line<'static>]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RenderedBlockCacheKey {
    content_hash: u64,
    code_len: usize,
    width: u16,
    theme: ThemeKey,
    quote_depth: usize,
    highlighter: u64,
}

#[derive(Clone, Debug)]
struct RenderedBlockCacheEntry {
    key: RenderedBlockCacheKey,
    source: Arc<str>,
    lines: Arc<[MarkdownLine]>,
    /// Some code was rendered plain, its highlighting deferred.
    deferred: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum MarkdownLineKind {
    #[default]
    Prose,
    /// Prose behind a prefix its wrapped rows keep: a quote's bars, a list
    /// item's marker or indentation. Each continuation row repeats the
    /// line's first `quote_columns` columns (the quote bars) and indents to
    /// `continuation_indent`.
    Hanging {
        continuation_indent: usize,
        quote_columns: usize,
    },
    Code,
    Table,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct MarkdownLine {
    pub(crate) line: Line<'static>,
    pub(crate) kind: MarkdownLineKind,
}

pub trait Highlighter: Send + Sync + 'static {
    fn highlight(&self, language: &str, code: &str, theme: &Theme) -> Arc<[Line<'static>]>;

    fn highlight_stable(&self, language: &str, code: &str, theme: &Theme) -> Arc<[Line<'static>]> {
        self.highlight(language, code, theme)
    }

    /// [`Self::highlight_stable`] when it is cheap — already cached, or
    /// nothing to highlight — else `None`, so a layout can render the code
    /// plain until it comes into view.
    fn cached_stable(
        &self,
        language: &str,
        code: &str,
        theme: &Theme,
    ) -> Option<Arc<[Line<'static>]>> {
        Some(self.highlight_stable(language, code, theme))
    }

    fn cache_key(&self) -> u64 {
        foldhash::fast::FixedState::default().hash_one((
            TypeId::of::<Self>(),
            std::ptr::from_ref(self).cast::<()>() as usize,
        ))
    }
}

#[derive(Default)]
pub struct PlainHighlighter;

impl Highlighter for PlainHighlighter {
    fn highlight(&self, _language: &str, code: &str, _theme: &Theme) -> Arc<[Line<'static>]> {
        plain_code_lines(code).into()
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct IncrementalHighlightKey {
    language: String,
    theme: ThemeKey,
    syntect_theme: &'static str,
}

#[derive(Debug)]
struct IncrementalHighlightEntry {
    complete_source: String,
    lines: Vec<Line<'static>>,
    highlight_state: HighlightState,
    parse_state: ParseState,
}

/// The bundled syntax definitions and themes. Loading them takes tens of
/// milliseconds, so [`warm_up_syntax_assets`] starts it in the background
/// as the process starts; the first highlight waits only for what is left.
static SYNTAXES: std::sync::LazyLock<SyntaxSet> =
    std::sync::LazyLock::new(SyntaxSet::load_defaults_newlines);
static THEMES: std::sync::LazyLock<ThemeSet> = std::sync::LazyLock::new(ThemeSet::load_defaults);

/// Begin loading the syntax highlighting assets on a background thread, so
/// the load overlaps the rest of startup instead of delaying the first
/// frame. Idempotent.
pub fn warm_up_syntax_assets() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("syntax-assets".into())
            .spawn(|| {
                std::sync::LazyLock::force(&SYNTAXES);
                std::sync::LazyLock::force(&THEMES);
            });
        // Without the thread the first highlight simply loads them inline.
        drop(spawned);
    });
}

pub struct SyntectHighlighter {
    plain: PlainHighlighter,
    cache: Mutex<HighlightCache>,
    incremental: Mutex<HashMap<IncrementalHighlightKey, IncrementalHighlightEntry>>,
    #[cfg(test)]
    highlight_calls: AtomicUsize,
    #[cfg(test)]
    incremental_bytes: AtomicUsize,
}

impl Default for SyntectHighlighter {
    fn default() -> Self {
        Self {
            plain: PlainHighlighter,
            cache: Mutex::new(HighlightCache::default()),
            incremental: Mutex::new(HashMap::new()),
            #[cfg(test)]
            highlight_calls: AtomicUsize::new(0),
            #[cfg(test)]
            incremental_bytes: AtomicUsize::new(0),
        }
    }
}

impl Highlighter for SyntectHighlighter {
    fn highlight(&self, language: &str, code: &str, theme: &Theme) -> Arc<[Line<'static>]> {
        #[cfg(test)]
        self.highlight_calls.fetch_add(1, Ordering::Relaxed);
        let language = normalized_language(language);
        let Some(syntax) = self
            .syntaxes()
            .find_syntax_by_token(&language)
            .or_else(|| self.syntaxes().find_syntax_by_extension(&language))
        else {
            return self.plain.highlight(&language, code, theme);
        };
        // Match syntax highlighting to the curated surface; colors quantize
        // away in mono.
        let theme_name = syntect_theme_name(theme);
        let Some(syntax_theme) = self.themes().themes.get(theme_name) else {
            return self.plain.highlight(&language, code, theme);
        };
        let complete_len = code.rfind('\n').map_or(0, |index| index + 1);
        let complete_source = &code[..complete_len];
        let partial_source = &code[complete_len..];
        let key = IncrementalHighlightKey {
            language: language.clone(),
            theme: theme.key(),
            syntect_theme: theme_name,
        };
        let mut cache = self
            .incremental
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = cache.entry(key).or_insert_with(|| {
            let highlighter = HighlightLines::new(syntax, syntax_theme);
            let (highlight_state, parse_state) = highlighter.state();
            IncrementalHighlightEntry {
                complete_source: String::new(),
                lines: Vec::new(),
                highlight_state,
                parse_state,
            }
        });
        let extends_cached = complete_source.starts_with(&entry.complete_source);
        let mut highlighter = if extends_cached {
            HighlightLines::from_state(
                syntax_theme,
                entry.highlight_state.clone(),
                entry.parse_state.clone(),
            )
        } else {
            entry.complete_source.clear();
            entry.lines.clear();
            HighlightLines::new(syntax, syntax_theme)
        };
        let appended = if extends_cached {
            &complete_source[entry.complete_source.len()..]
        } else {
            complete_source
        };
        #[cfg(test)]
        self.incremental_bytes
            .fetch_add(appended.len() + partial_source.len(), Ordering::Relaxed);
        if append_highlighted_lines(
            &mut highlighter,
            appended,
            self.syntaxes(),
            theme,
            &mut entry.lines,
        )
        .is_err()
        {
            let reset = HighlightLines::new(syntax, syntax_theme);
            let (highlight_state, parse_state) = reset.state();
            entry.complete_source.clear();
            entry.lines.clear();
            entry.highlight_state = highlight_state;
            entry.parse_state = parse_state;
            return self.plain.highlight(language.as_str(), code, theme);
        }
        entry.complete_source.clear();
        entry.complete_source.push_str(complete_source);
        let (highlight_state, parse_state) = highlighter.state();
        entry.highlight_state = highlight_state;
        entry.parse_state = parse_state;

        let mut lines = entry.lines.clone();
        if !partial_source.is_empty() {
            let mut partial = HighlightLines::from_state(
                syntax_theme,
                entry.highlight_state.clone(),
                entry.parse_state.clone(),
            );
            if append_highlighted_lines(
                &mut partial,
                partial_source,
                self.syntaxes(),
                theme,
                &mut lines,
            )
            .is_err()
            {
                return self.plain.highlight(language.as_str(), code, theme);
            }
        }
        if lines.is_empty() {
            lines.push(Line::default());
        }
        lines.into()
    }

    fn highlight_stable(&self, language: &str, code: &str, theme: &Theme) -> Arc<[Line<'static>]> {
        let incremental_key = IncrementalHighlightKey {
            language: normalized_language(language),
            theme: theme.key(),
            syntect_theme: syntect_theme_name(theme),
        };
        self.incremental
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&incremental_key);
        let key = HighlightCacheKey {
            content_hash: foldhash::fast::FixedState::default().hash_one((language, code)),
            code_len: code.len(),
            language: language.to_owned(),
            theme: theme.key(),
            syntect_theme: syntect_theme_name(theme),
        };
        {
            let mut cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache.set_theme(theme.key());
            if let Some(lines) = cache.get(&key, code) {
                return lines;
            }
        }

        #[cfg(test)]
        self.highlight_calls.fetch_add(1, Ordering::Relaxed);
        let lines = self.highlight_fresh(language, code, theme);
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.set_theme(theme.key());
        cache.insert(key, code, Arc::clone(&lines));
        lines
    }

    fn cached_stable(
        &self,
        language: &str,
        code: &str,
        theme: &Theme,
    ) -> Option<Arc<[Line<'static>]>> {
        let normalized = normalized_language(language);
        let known = self
            .syntaxes()
            .find_syntax_by_token(&normalized)
            .or_else(|| self.syntaxes().find_syntax_by_extension(&normalized))
            .is_some()
            && self.themes().themes.contains_key(syntect_theme_name(theme));
        if !known {
            return Some(self.plain.highlight(&normalized, code, theme));
        }
        let key = HighlightCacheKey {
            content_hash: foldhash::fast::FixedState::default().hash_one((language, code)),
            code_len: code.len(),
            language: language.to_owned(),
            theme: theme.key(),
            syntect_theme: syntect_theme_name(theme),
        };
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.set_theme(theme.key());
        cache.get(&key, code)
    }
}

impl SyntectHighlighter {
    fn syntaxes(&self) -> &'static SyntaxSet {
        &SYNTAXES
    }

    fn themes(&self) -> &'static ThemeSet {
        &THEMES
    }

    fn highlight_fresh(&self, language: &str, code: &str, theme: &Theme) -> Arc<[Line<'static>]> {
        let language = normalized_language(language);
        let Some(syntax) = self
            .syntaxes()
            .find_syntax_by_token(&language)
            .or_else(|| self.syntaxes().find_syntax_by_extension(&language))
        else {
            return self.plain.highlight(&language, code, theme);
        };
        let Some(syntax_theme) = self.themes().themes.get(syntect_theme_name(theme)) else {
            return self.plain.highlight(&language, code, theme);
        };
        let mut highlighter = HighlightLines::new(syntax, syntax_theme);
        let mut lines = Vec::new();
        if append_highlighted_lines(&mut highlighter, code, self.syntaxes(), theme, &mut lines)
            .is_err()
        {
            return self.plain.highlight(&language, code, theme);
        }
        if lines.is_empty() {
            lines.push(Line::default());
        }
        lines.into()
    }
}

fn append_highlighted_lines(
    highlighter: &mut HighlightLines<'_>,
    source: &str,
    syntaxes: &SyntaxSet,
    theme: &Theme,
    lines: &mut Vec<Line<'static>>,
) -> Result<(), syntect::Error> {
    for source_line in LinesWithEndings::from(source) {
        let ranges = highlighter.highlight_line(source_line, syntaxes)?;
        let spans = ranges
            .into_iter()
            .filter_map(|(syntect_style, content)| {
                let content = content.strip_suffix('\n').unwrap_or(content);
                let content = content.strip_suffix('\r').unwrap_or(content);
                (!content.is_empty()).then(|| {
                    Span::styled(
                        content.to_owned(),
                        terminal_style_from_syntect(syntect_style, theme),
                    )
                })
            })
            .collect::<Vec<_>>();
        lines.push(Line::from(spans));
    }
    Ok(())
}

#[cfg(test)]
impl SyntectHighlighter {
    fn highlight_calls(&self) -> usize {
        self.highlight_calls.load(Ordering::Relaxed)
    }

    fn incremental_bytes(&self) -> usize {
        self.incremental_bytes.load(Ordering::Relaxed)
    }

    fn set_cache_budget(&self, budget_bytes: usize) {
        let mut cache = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.entries = HashMap::new();
        cache.recency = BTreeMap::new();
        cache.used_bytes = 0;
        cache.budget_bytes = budget_bytes;
    }
}

fn syntect_theme_name(theme: &Theme) -> &'static str {
    match theme.key().kind {
        ThemeKind::Dark => "base16-eighties.dark",
        ThemeKind::Default => "InspiredGitHub",
    }
}

fn terminal_style_from_syntect(syntect_style: SyntectStyle, theme: &Theme) -> Style {
    let mut style = Style::default();
    if let Some(color) = theme.quantize_rgb(
        syntect_style.foreground.r,
        syntect_style.foreground.g,
        syntect_style.foreground.b,
    ) {
        style = style.fg(color);
    }
    let mut modifiers = Modifier::empty();
    if syntect_style.font_style.contains(FontStyle::BOLD) {
        modifiers |= Modifier::BOLD;
    }
    if syntect_style.font_style.contains(FontStyle::ITALIC) {
        modifiers |= Modifier::ITALIC;
    }
    if syntect_style.font_style.contains(FontStyle::UNDERLINE) {
        modifiers |= Modifier::UNDERLINED;
    }
    style.add_modifier(modifiers)
}

fn plain_code_lines(code: &str) -> Vec<Line<'static>> {
    let mut lines = code
        .lines()
        .map(|line| Line::from(line.strip_suffix('\r').unwrap_or(line).to_owned()))
        .collect::<Vec<_>>();
    if lines.is_empty() {
        lines.push(Line::default());
    }
    lines
}

// --- Table layout -----------------------------------------------------------
//
// Terminal-native tables: accessible box borders, a distinct header style
// (bold in every theme, colored where available), per-column alignment, and
// deterministic width allocation. Narrow terminals fall back to a stacked
// `Header: value` representation.

use pulldown_cmark::Alignment;
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr;

/// Display width of one rendered cell (widest span sequence).
fn cell_width(spans: &[Span<'static>]) -> usize {
    spans
        .iter()
        .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
        .sum()
}

/// A line break inside a table cell (a `<br>`), as the cell's spans carry
/// it.
const CELL_BREAK: &str = "\n";

/// Display width of a cell's widest line.
fn cell_line_width(spans: &[Span<'static>]) -> usize {
    spans
        .split(|span| span.content == CELL_BREAK)
        .map(cell_width)
        .max()
        .unwrap_or(0)
}

/// Deterministic column widths for the available text width. Natural widths
// shrink proportionally (columns at least 3 wide); the total never exceeds
/// `available` when the table fits, otherwise a stacked fallback is used.
fn table_columns(natural: &[usize], available: usize) -> Option<Vec<usize>> {
    let columns = natural.len();
    if columns == 0 {
        return None;
    }
    let borders = columns * 3 + 1; // "│ " per column + closing "│"
    let budget = available.saturating_sub(borders);
    let minimum = columns * 3;
    if budget < minimum.max(8) {
        return None;
    }
    let budget = budget.max(minimum);
    let total: usize = natural.iter().sum();
    if total <= budget {
        return Some(natural.to_vec());
    }
    // Shrink the widest columns first, never below 3.
    let mut widths: Vec<usize> = natural.to_vec();
    let mut overflow = total - budget;
    while overflow > 0 {
        let Some((index, widest)) = widths
            .iter()
            .enumerate()
            .max_by_key(|(_, width)| *width)
            .map(|(index, width)| (index, *width))
        else {
            break;
        };
        if widest <= 3 {
            break;
        }
        widths[index] -= 1;
        overflow -= 1;
    }
    Some(widths)
}

/// Wrap cell spans to a column width on grapheme boundaries, preserving
/// styles and alignment padding per wrapped row.
fn wrap_cell(
    spans: &[Span<'static>],
    width: usize,
    alignment: Alignment,
) -> Vec<Vec<Span<'static>>> {
    let width = width.max(1);
    let mut words: Vec<Vec<Span<'static>>> = Vec::new();
    let mut word = Vec::new();
    for span in spans {
        if span.content == CELL_BREAK {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            words.push(vec![span.clone()]);
            continue;
        }
        for grapheme in span.content.graphemes(true) {
            let is_space = grapheme.chars().all(char::is_whitespace);
            if is_space && !word.is_empty() {
                word.push(Span::styled(grapheme.to_owned(), span.style));
                words.push(std::mem::take(&mut word));
            } else if let Some(last) = word.last_mut()
                && last.style == span.style
            {
                last.content.to_mut().push_str(grapheme);
            } else {
                word.push(Span::styled(grapheme.to_owned(), span.style));
            }
        }
    }
    if !word.is_empty() {
        words.push(word);
    }

    let mut rows: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    let mut column = 0usize;
    for word in words {
        if word.iter().any(|span| span.content == CELL_BREAK) {
            rows.push(Vec::new());
            column = 0;
            continue;
        }
        let word_width = cell_width(&word);
        if column > 0 && column + word_width > width {
            rows.push(Vec::new());
            column = 0;
        }
        if word_width <= width {
            column += word_width;
            rows.last_mut().expect("one row").extend(word);
            continue;
        }
        for span in word {
            for grapheme in span.content.graphemes(true) {
                let grapheme_width = UnicodeWidthStr::width(grapheme).max(1);
                if column > 0 && column + grapheme_width > width {
                    rows.push(Vec::new());
                    column = 0;
                }
                if let Some(last) = rows.last_mut().and_then(|row| row.last_mut())
                    && last.style == span.style
                {
                    last.content.to_mut().push_str(grapheme);
                } else {
                    rows.last_mut()
                        .expect("one row")
                        .push(Span::styled(grapheme.to_owned(), span.style));
                }
                column += grapheme_width;
            }
        }
    }
    // Alignment is applied at line assembly; here rows are raw cell content.
    let _ = alignment;
    rows
}

fn pad_cell(
    mut spans: Vec<Span<'static>>,
    width: usize,
    alignment: Alignment,
) -> Vec<Span<'static>> {
    let used = cell_width(&spans);
    if used > width {
        let mut truncated = Vec::new();
        let mut remaining = width;
        for span in spans {
            let mut content = String::new();
            for grapheme in span.content.graphemes(true) {
                let grapheme_width = UnicodeWidthStr::width(grapheme).max(1);
                if grapheme_width > remaining {
                    break;
                }
                content.push_str(grapheme);
                remaining -= grapheme_width;
            }
            if !content.is_empty() {
                truncated.push(Span::styled(content, span.style));
            }
            if remaining == 0 {
                break;
            }
        }
        return truncated;
    }
    if used >= width {
        return spans;
    }
    let padding = width - used;
    let (left, right) = match alignment {
        Alignment::Left => (0, padding),
        Alignment::Right => (padding, 0),
        Alignment::Center => (padding / 2, padding - padding / 2),
        Alignment::None => (0, padding),
    };
    let mut padded = Vec::new();
    if left > 0 {
        padded.push(Span::raw(" ".repeat(left)));
    }
    padded.append(&mut spans);
    if right > 0 {
        padded.push(Span::raw(" ".repeat(right)));
    }
    padded
}

/// Sanitize cell text: control characters (except those already handled by
/// the parser) render as the replacement character so terminal control
/// sequences can never be injected through table content.
fn sanitize_cell(spans: Vec<Span<'static>>) -> Vec<Span<'static>> {
    let sanitized = spans
        .into_iter()
        .map(|span| {
            if span.content == CELL_BREAK {
                return span;
            }
            let content = span
                .content
                .chars()
                .map(|character| {
                    if character.is_control() && character != '\t' {
                        '\u{FFFD}'
                    } else {
                        character
                    }
                })
                .collect::<String>();
            Span::styled(content, span.style)
        })
        .collect();
    expand_tabs_in_spans(sanitized)
}

fn border_row(
    left: &str,
    junction: &str,
    right: &str,
    widths: &[usize],
    prefix: &[Span<'static>],
    theme: &Theme,
) -> Line<'static> {
    let mut spans = prefix.to_vec();
    spans.push(Span::styled(left.to_owned(), theme.code_border()));
    for (index, width) in widths.iter().enumerate() {
        spans.push(Span::styled("─".repeat(width + 2), theme.code_border()));
        spans.push(Span::styled(
            if index + 1 == widths.len() {
                right.to_owned()
            } else {
                junction.to_owned()
            },
            theme.code_border(),
        ));
    }
    Line::from(spans)
}

fn cell_row(
    cells: &[Vec<Span<'static>>],
    widths: &[usize],
    alignments: &[Alignment],
    prefix: &[Span<'static>],
    theme: &Theme,
    style: Style,
) -> Vec<Line<'static>> {
    let wrapped: Vec<Vec<Vec<Span<'static>>>> = cells
        .iter()
        .enumerate()
        .map(|(index, cell)| {
            wrap_cell(
                cell,
                widths.get(index).copied().unwrap_or(3),
                alignments.get(index).copied().unwrap_or(Alignment::None),
            )
        })
        .collect();
    let height = wrapped.iter().map(Vec::len).max().unwrap_or(1);
    let mut lines = Vec::new();
    for row in 0..height {
        let mut spans = prefix.to_vec();
        spans.push(Span::styled("│ ".to_owned(), theme.code_border()));
        for (index, width) in widths.iter().enumerate() {
            let cell = wrapped
                .get(index)
                .and_then(|rows| rows.get(row))
                .cloned()
                .unwrap_or_default();
            let mut padded = pad_cell(
                sanitize_cell(cell),
                *width,
                alignments.get(index).copied().unwrap_or(Alignment::None),
            );
            for span in &mut padded {
                span.style = span.style.patch(style);
            }
            spans.append(&mut padded);
            spans.push(Span::styled(
                if index + 1 == widths.len() {
                    " │".to_owned()
                } else {
                    " │ ".to_owned()
                },
                theme.code_border(),
            ));
        }
        lines.push(Line::from(spans));
    }
    lines
}

fn render_table(
    alignments: &[Alignment],
    header: &[Vec<Span<'static>>],
    rows: &[Vec<Vec<Span<'static>>>],
    prefix: &[Span<'static>],
    available: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let columns = alignments.len().max(header.len());
    let mut natural = vec![3usize; columns];
    for (index, width) in natural.iter_mut().enumerate() {
        if let Some(cell) = header.get(index) {
            *width = (*width).max(cell_line_width(cell));
        }
        for row in rows {
            if let Some(cell) = row.get(index) {
                *width = (*width).max(cell_line_width(cell));
            }
        }
        *width = (*width).min(48);
    }
    let Some(widths) = table_columns(&natural, available) else {
        // Stacked fallback: one "Header: value" row per body cell.
        let mut lines = Vec::new();
        for row in rows {
            for (index, cell) in row.iter().enumerate() {
                let header_text = header
                    .get(index)
                    .map(|spans| {
                        spans
                            .iter()
                            .map(|span| match span.content.as_ref() {
                                CELL_BREAK => " ",
                                content => content,
                            })
                            .collect::<String>()
                    })
                    .filter(|text| !text.is_empty())
                    .unwrap_or_else(|| format!("column {}", index + 1));
                let marker = if available >= 2 { "· " } else { "" };
                let mut spans = vec![
                    Span::styled(marker.to_owned(), theme.code_border()),
                    Span::styled(format!("{header_text}: "), theme.heading()),
                ];
                spans.extend(sanitize_cell(cell.clone()));
                let wrapped = wrap_cell(
                    &spans,
                    available.saturating_sub(UnicodeWidthStr::width(marker)),
                    Alignment::Left,
                );
                for row in wrapped {
                    let mut line = prefix.to_vec();
                    line.extend(row);
                    lines.push(Line::from(line));
                }
            }
        }
        if lines.is_empty() {
            let marker = if available >= 2 { "· " } else { "" };
            let wrapped = wrap_cell(
                &[Span::styled(
                    format!("{marker}(empty table)"),
                    theme.muted(),
                )],
                available.saturating_sub(UnicodeWidthStr::width(marker)),
                Alignment::Left,
            );
            for row in wrapped {
                let mut line = prefix.to_vec();
                line.extend(row);
                lines.push(Line::from(line));
            }
        }
        return lines;
    };
    let mut lines = vec![border_row("┌", "┬", "┐", &widths, prefix, theme)];
    lines.extend(cell_row(
        header,
        &widths,
        alignments,
        prefix,
        theme,
        theme.heading(),
    ));
    lines.push(border_row("├", "┼", "┤", &widths, prefix, theme));
    for row in rows {
        lines.extend(cell_row(
            row,
            &widths,
            alignments,
            prefix,
            theme,
            theme.body(),
        ));
    }
    lines.push(border_row("└", "┴", "┘", &widths, prefix, theme));
    lines
}

pub fn render_markdown(
    document: &MarkdownDocument,
    theme: &Theme,
    highlighter: &dyn Highlighter,
) -> Vec<Line<'static>> {
    render_markdown_width(document, theme, highlighter, u16::MAX)
}

/// Render with a known text width so tables can allocate columns and fall
/// back to a stacked form on narrow terminals. `u16::MAX` means unbounded.
pub fn render_markdown_width(
    document: &MarkdownDocument,
    theme: &Theme,
    highlighter: &dyn Highlighter,
    width: u16,
) -> Vec<Line<'static>> {
    render_markdown_lines_width(document, theme, highlighter, width)
        .into_iter()
        .map(|line| line.line)
        .collect()
}

pub(crate) fn render_markdown_lines_width(
    document: &MarkdownDocument,
    theme: &Theme,
    highlighter: &dyn Highlighter,
    width: u16,
) -> Vec<MarkdownLine> {
    let mut lines = Vec::new();
    for (block, _) in render_markdown_blocks_width(document, theme, highlighter, width, false) {
        if !lines.is_empty() {
            lines.push(MarkdownLine::default());
        }
        lines.extend(block.iter().cloned());
    }
    if lines.is_empty() {
        lines.push(MarkdownLine::default());
    }
    lines
}

/// The document's top-level blocks rendered one by one, empty blocks
/// dropped: [`render_markdown_lines_width`] joins them with one blank line.
/// A settled block comes back as the very allocation its block cache holds,
/// so a caller can recognize an unchanged block by pointer and reuse what it
/// derived from it.
///
/// With `defer`, a settled block whose code is not highlighted yet renders
/// it plain and comes back with its [`DeferredHighlight`], so a long
/// transcript highlights only what scrolls into view.
pub(crate) fn render_markdown_blocks_width(
    document: &MarkdownDocument,
    theme: &Theme,
    highlighter: &dyn Highlighter,
    width: u16,
    defer: bool,
) -> Vec<(Arc<[MarkdownLine]>, Option<DeferredHighlight>)> {
    let highlighter_key = highlighter.cache_key();
    let stable_tail = if document.is_finished() {
        document.tail_blocks()
    } else {
        &[]
    };
    let mut blocks = document
        .stable_blocks()
        .iter()
        .chain(stable_tail)
        .map(|block| render_stable_block(block, theme, highlighter, highlighter_key, width, defer))
        .collect::<Vec<_>>();
    // The streaming tail renders block by block like the stable prefix, so a
    // block looks the same before and after it settles.
    if !document.is_finished() {
        blocks.extend(document.tail_blocks().iter().map(|block| {
            let (lines, _) = render_block(block, false, theme, highlighter, width, false);
            (lines.into(), None)
        }));
    }
    blocks.retain(|(block, _)| !block.is_empty());
    blocks
}

/// Drop the rendered lines each block of `document` keeps for its last
/// width, keeping its highlighted code.
pub(crate) fn release_rendered(document: &MarkdownDocument) {
    for block in document.blocks() {
        block_cache(block)
            .rendered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
}

/// One settled block's rendered lines, from its per-block cache when the
/// width, theme and highlighter still match.
fn render_stable_block(
    block: &MarkdownBlock,
    theme: &Theme,
    highlighter: &dyn Highlighter,
    highlighter_key: u64,
    width: u16,
    defer: bool,
) -> (Arc<[MarkdownLine]>, Option<DeferredHighlight>) {
    let key = RenderedBlockCacheKey {
        content_hash: block.content_hash(),
        code_len: block.content_len(),
        width,
        theme: theme.key(),
        quote_depth: 0,
        highlighter: highlighter_key,
    };
    let cache = block_cache(block);
    let defer = defer && !cache.highlight_requested.load(AtomicOrdering::Relaxed);
    let cached = cache
        .rendered
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .filter(|entry| {
            entry.key == key && entry.source == *block.source() && (defer || !entry.deferred)
        })
        .map(|entry| (Arc::clone(&entry.lines), entry.deferred));
    let (lines, deferred) = cached.unwrap_or_else(|| {
        let (rendered, deferred) = render_block(block, true, theme, highlighter, width, defer);
        let rendered: Arc<[MarkdownLine]> = rendered.into();
        *cache
            .rendered
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(RenderedBlockCacheEntry {
            key,
            source: Arc::clone(block.source()),
            lines: Arc::clone(&rendered),
            deferred,
        });
        if !deferred {
            cache
                .highlight_requested
                .store(false, AtomicOrdering::Relaxed);
        }
        (rendered, deferred)
    });
    (lines, deferred.then_some(DeferredHighlight(cache)))
}

/// One block's lines, and whether any of its code was left plain because
/// `defer` held and its highlighting was not cached.
fn render_block(
    block: &MarkdownBlock,
    stable: bool,
    theme: &Theme,
    highlighter: &dyn Highlighter,
    width: u16,
    defer: bool,
) -> (Vec<MarkdownLine>, bool) {
    let cache = stable.then(|| block_cache(block));
    let mut renderer = MarkdownRenderer::new(theme, highlighter);
    renderer.width = usize::from(width);
    renderer.begin_block(stable);
    renderer.defer_highlight = defer;
    if let Some(cache) = &cache {
        renderer.block_highlights = Some((&cache.highlights, highlighter.cache_key()));
    }
    for event in block.events() {
        renderer.event(event);
    }
    // Stable blocks render independently for cacheability. This flush is
    // intentionally a block boundary, so trailing HTML/footnote text cannot
    // merge into the following paragraph as it did before block caching.
    renderer.flush();
    (renderer.lines, renderer.deferred_highlight)
}

pub(crate) fn normalized_language(language: &str) -> String {
    let language = language
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .trim_matches(['{', '}'])
        .trim_start_matches('.')
        .to_ascii_lowercase();
    match language.as_str() {
        "rs" => "rust".into(),
        "sh" | "shell" | "zsh" => "bash".into(),
        "js" | "jsx" => "javascript".into(),
        "ts" | "tsx" => "typescript".into(),
        "py" => "python".into(),
        "rb" => "ruby".into(),
        "yml" => "yaml".into(),
        "md" => "markdown".into(),
        "c++" => "cpp".into(),
        "c#" => "cs".into(),
        _ => language,
    }
}

/// Half-block caps around a tinted inline-code chip: the right half of the
/// cell before the code and the left half of the cell after it are filled
/// with the chip colour. Copy extraction drops them by their cap style.
pub(crate) const INLINE_CODE_OPEN: &str = "▐";
pub(crate) const INLINE_CODE_CLOSE: &str = "▌";

struct MarkdownRenderer<'a> {
    theme: &'a Theme,
    highlighter: &'a dyn Highlighter,
    width: usize,
    lines: Vec<MarkdownLine>,
    current: Vec<Span<'static>>,
    current_kind: MarkdownLineKind,
    styles: Vec<Style>,
    lists: Vec<ListState>,
    quote_depth: usize,
    code: Option<CodeCapture>,
    links: Vec<LinkCapture>,
    image_depth: usize,
    table: Option<TableCapture<'a>>,
    stable_block: bool,
    /// The settled block's highlight memo, and the ordinal of the next code
    /// block within it.
    block_highlights: Option<(&'a Mutex<Vec<BlockHighlight>>, u64)>,
    code_ordinal: usize,
    /// Render settled code plain unless its highlighting is cached...
    defer_highlight: bool,
    /// ...and whether any was.
    deferred_highlight: bool,
}

/// In-progress table capture. Cell inline markup uses a nested renderer so
/// emphasis/links/inline code keep their semantic styles inside cells.
struct TableCapture<'a> {
    alignments: Vec<pulldown_cmark::Alignment>,
    header: Vec<Vec<Span<'static>>>,
    rows: Vec<Vec<Vec<Span<'static>>>>,
    current_row: Vec<Vec<Span<'static>>>,
    cell: Option<Box<MarkdownRenderer<'a>>>,
}

struct ListState {
    next: Option<u64>,
    item_content_indent: Option<usize>,
}

struct CodeCapture {
    language: String,
    code: String,
    stable: bool,
}

/// An open link or image: where it goes, and the text it shows so far.
struct LinkCapture {
    destination: String,
    /// The text is the destination itself (`<https://…>`, or a bare URL),
    /// so it is not repeated after the text.
    autolink: bool,
    text: String,
}

impl<'a> MarkdownRenderer<'a> {
    fn new(theme: &'a Theme, highlighter: &'a dyn Highlighter) -> Self {
        Self {
            theme,
            highlighter,
            width: usize::MAX,
            lines: Vec::new(),
            current: Vec::new(),
            current_kind: MarkdownLineKind::Prose,
            styles: vec![theme.body()],
            lists: Vec::new(),
            quote_depth: 0,
            code: None,
            links: Vec::new(),
            image_depth: 0,
            table: None,
            stable_block: false,
            block_highlights: None,
            code_ordinal: 0,
            defer_highlight: false,
            deferred_highlight: false,
        }
    }

    fn begin_block(&mut self, stable_block: bool) {
        self.stable_block = stable_block;
    }

    fn event(&mut self, event: &Event<'static>) {
        if let Some(code) = &mut self.code {
            match event {
                Event::Text(text) => code.code.push_str(text),
                Event::End(TagEnd::CodeBlock) => self.finish_code(),
                _ => {}
            }
            return;
        }
        // Inside a table, structure events drive the capture; everything else
        // is forwarded into the active cell renderer.
        if self.table.is_some()
            && !matches!(
                event,
                Event::Start(Tag::Table(_) | Tag::TableHead | Tag::TableRow | Tag::TableCell)
                    | Event::End(
                        TagEnd::Table | TagEnd::TableHead | TagEnd::TableRow | TagEnd::TableCell
                    )
            )
        {
            if let Some(cell) = self
                .table
                .as_mut()
                .and_then(|table| table.cell.as_deref_mut())
            {
                cell.event(event);
            }
            return;
        }
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(*tag),
            // An attach tag of a reply is its file's name, which the lines
            // under the text list (message attachments spec section 6).
            Event::Html(text) | Event::InlineHtml(text) if text.contains("<attach") => {
                for piece in cookie_agent_protocol::split_attach_tags(text) {
                    match piece {
                        cookie_agent_protocol::HtmlPiece::Text(text) => self.text(text),
                        cookie_agent_protocol::HtmlPiece::Tag(tag) => self.span(
                            format!("📎 {}", tag.label()),
                            self.styles
                                .last()
                                .copied()
                                .unwrap_or_default()
                                .patch(self.theme.link()),
                        ),
                    }
                }
            }
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => self.text(text),
            // Inline code is marked by its own colour where the theme has
            // one, by a tinted chip widened with half-block caps where the
            // theme tints it, and otherwise by its backticks.
            Event::Code(code) => {
                let style = self
                    .styles
                    .last()
                    .copied()
                    .unwrap_or_default()
                    .patch(self.theme.inline_code());
                match self.theme.inline_code_cap() {
                    Some(cap) => {
                        self.span(INLINE_CODE_OPEN.to_owned(), cap);
                        self.span(code.to_string(), style);
                        self.span(INLINE_CODE_CLOSE.to_owned(), cap);
                    }
                    None if self.theme.inline_code_is_coloured() => {
                        self.span(code.to_string(), style);
                    }
                    None => self.span(format!("`{code}`"), style),
                }
            }
            // Math reads as Unicode in the code colour where the theme has
            // one, else in italics, as TeX sets it.
            Event::InlineMath(tex) => {
                let style = self.math_style();
                self.span(math::inline(tex), style);
            }
            // Displayed math stands on lines of its own, indented; laid out
            // on several lines, they clip rather than wrap, as a table's do.
            Event::DisplayMath(tex) => {
                let style = self.math_style();
                let lines = math::display(tex);
                let laid_out = lines.len() > 1;
                // A line break before the formula left only the line's
                // prefix, which each of its lines takes again.
                if self
                    .current
                    .iter()
                    .all(|span| span.content.trim_matches(['>', ' ']).is_empty())
                {
                    self.current.clear();
                    self.current_kind = MarkdownLineKind::Prose;
                }
                self.flush();
                for line in lines {
                    self.start_line_prefix();
                    self.span(DISPLAY_MATH_INDENT.to_owned(), self.theme.body());
                    self.span(line, style);
                    if laid_out {
                        self.current_kind = MarkdownLineKind::Table;
                    }
                    self.flush();
                }
            }
            // Each block renders on its own, so a footnote shows the label
            // it was written with rather than a number.
            Event::FootnoteReference(reference) => {
                self.span(format!("[{reference}]"), self.theme.link());
            }
            Event::SoftBreak => self.text(" "),
            Event::HardBreak => {
                self.flush();
                self.start_line_prefix();
            }
            Event::Rule => {
                self.flush();
                self.start_line_prefix();
                let prefix_width = cell_width(&self.current);
                let rule_width = if self.width == usize::from(u16::MAX) {
                    16
                } else {
                    self.width.saturating_sub(prefix_width)
                };
                self.span("─".repeat(rule_width), self.theme.muted());
                self.flush();
            }
            Event::TaskListMarker(done) => self.span(
                if *done { "[x] " } else { "[ ] " }.into(),
                self.theme.tool(),
            ),
        }
    }

    fn start(&mut self, tag: &Tag<'static>) {
        match tag {
            Tag::Paragraph => self.start_line_prefix(),
            Tag::Heading { level, .. } => {
                self.flush();
                self.start_line_prefix();
                let style = match level {
                    HeadingLevel::H1 => self
                        .theme
                        .heading()
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                    HeadingLevel::H2 => self.theme.heading().remove_modifier(Modifier::UNDERLINED),
                    HeadingLevel::H3 | HeadingLevel::H4 | HeadingLevel::H5 | HeadingLevel::H6 => {
                        self.theme
                            .heading()
                            .remove_modifier(Modifier::BOLD | Modifier::UNDERLINED)
                            .add_modifier(Modifier::ITALIC)
                    }
                };
                self.styles.push(style);
            }
            // What the quote holds starts its own lines; an alert's kind
            // is a title line of its own.
            Tag::BlockQuote(kind) => {
                self.flush();
                self.quote_depth += 1;
                if let Some(kind) = kind {
                    self.start_line_prefix();
                    self.span(
                        format!("{kind:?}").to_uppercase(),
                        self.theme.quote().add_modifier(Modifier::BOLD),
                    );
                    self.flush();
                }
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                self.code = Some(CodeCapture {
                    language: match kind {
                        CodeBlockKind::Indented => String::new(),
                        CodeBlockKind::Fenced(language) => language.to_string(),
                    },
                    code: String::new(),
                    stable: self.stable_block,
                });
            }
            Tag::List(start) => {
                self.flush();
                self.lists.push(ListState {
                    next: *start,
                    item_content_indent: None,
                });
            }
            Tag::Item => {
                self.flush();
                self.start_quote_prefix();
                // A nested list stands under its parent item's text.
                let indent = self
                    .lists
                    .iter()
                    .rev()
                    .skip(1)
                    .find_map(|list| list.item_content_indent)
                    .unwrap_or(0)
                    .saturating_sub(cell_width(&self.current));
                if indent > 0 {
                    self.span(spaces(indent).into_owned(), self.theme.body());
                }
                let marker = self.lists.last_mut().map_or_else(
                    || "• ".to_owned(),
                    |list| match &mut list.next {
                        Some(next) => {
                            let marker = format!("{next}. ");
                            *next += 1;
                            marker
                        }
                        None => "• ".to_owned(),
                    },
                );
                self.span(marker, self.theme.tool());
                let continuation_indent = cell_width(&self.current);
                self.current_kind = MarkdownLineKind::Hanging {
                    continuation_indent,
                    quote_columns: self.quote_columns(),
                };
                if let Some(list) = self.lists.last_mut() {
                    list.item_content_indent = Some(continuation_indent);
                }
            }
            Tag::Table(alignments) => {
                self.flush();
                self.table = Some(TableCapture {
                    alignments: alignments.clone(),
                    header: Vec::new(),
                    rows: Vec::new(),
                    current_row: Vec::new(),
                    cell: None,
                });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.current_row = Vec::new();
                }
            }
            Tag::TableCell => {
                if let Some(table) = &mut self.table {
                    table.cell = Some(Box::new(MarkdownRenderer::new(
                        self.theme,
                        self.highlighter,
                    )));
                }
            }
            Tag::Emphasis => self.push_modifier(Modifier::ITALIC),
            Tag::Strong => self.push_modifier(Modifier::BOLD),
            Tag::Strikethrough => self.push_modifier(Modifier::CROSSED_OUT),
            Tag::Link {
                dest_url,
                link_type,
                ..
            } => {
                self.links.push(LinkCapture {
                    destination: dest_url.to_string(),
                    autolink: matches!(
                        link_type,
                        pulldown_cmark::LinkType::Autolink | pulldown_cmark::LinkType::Email
                    ),
                    text: String::new(),
                });
                self.styles.push(self.theme.link());
            }
            Tag::Image { dest_url, .. } => {
                self.image_depth += 1;
                self.links.push(LinkCapture {
                    destination: dest_url.to_string(),
                    autolink: false,
                    text: String::new(),
                });
                self.span("[image: ".into(), self.theme.link());
            }
            // A definition hangs behind its label, as a list item behind
            // its marker.
            Tag::FootnoteDefinition(label) => {
                self.flush();
                self.start_quote_prefix();
                self.span(format!("[{label}]"), self.theme.link());
                self.span(" ".to_owned(), self.theme.body());
                let continuation_indent = cell_width(&self.current);
                self.current_kind = MarkdownLineKind::Hanging {
                    continuation_indent,
                    quote_columns: self.quote_columns(),
                };
                self.lists.push(ListState {
                    next: None,
                    item_content_indent: Some(continuation_indent),
                });
            }
            Tag::HtmlBlock
            | Tag::MetadataBlock(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Superscript
            | Tag::Subscript => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.flush(),
            TagEnd::Item => {
                self.flush();
                if let Some(list) = self.lists.last_mut() {
                    list.item_content_indent = None;
                }
            }
            TagEnd::Heading(_) => {
                self.styles.pop();
                self.flush();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote_depth = self.quote_depth.saturating_sub(1);
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::Table => self.finish_table(),
            TagEnd::TableHead => {
                if let Some(table) = &mut self.table {
                    table.header = std::mem::take(&mut table.current_row);
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    table.rows.push(std::mem::take(&mut table.current_row));
                }
            }
            // A cell keeps every line it has, a `<br>` breaking them.
            TagEnd::TableCell => {
                if let Some(table) = &mut self.table
                    && let Some(cell) = table.cell.take()
                {
                    let mut spans = Vec::new();
                    for (index, line) in cell.finish().into_iter().enumerate() {
                        if index > 0 {
                            spans.push(Span::raw(CELL_BREAK));
                        }
                        spans.extend(line.line.spans);
                    }
                    table.current_row.push(spans);
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            // A link shows where it goes after its text, unless the text
            // is where it goes.
            TagEnd::Link => {
                self.styles.pop();
                if let Some(link) = self.links.pop() {
                    let text = link.text.trim();
                    let shown = link.autolink
                        || text == link.destination
                        || link.destination.strip_prefix("mailto:") == Some(text);
                    if !shown {
                        self.span(format!(" <{}>", link.destination), self.theme.link());
                    }
                }
            }
            TagEnd::Image => {
                if let Some(link) = self.links.pop() {
                    self.span(format!(" -> {}]", link.destination), self.theme.link());
                }
                self.image_depth = self.image_depth.saturating_sub(1);
            }
            TagEnd::FootnoteDefinition => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::CodeBlock
            | TagEnd::HtmlBlock
            | TagEnd::MetadataBlock(_)
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript => {}
        }
    }

    fn math_style(&self) -> Style {
        let style = self.styles.last().copied().unwrap_or_default();
        if self.theme.inline_code_is_coloured() {
            style.patch(self.theme.inline_code())
        } else {
            style.add_modifier(Modifier::ITALIC)
        }
    }

    fn push_modifier(&mut self, modifier: Modifier) {
        let style = self
            .styles
            .last()
            .copied()
            .unwrap_or_default()
            .add_modifier(modifier);
        self.styles.push(style);
    }

    fn text(&mut self, text: &str) {
        for (index, part) in text.split('\n').enumerate() {
            if index > 0 {
                self.flush();
                self.start_line_prefix();
            }
            if !part.is_empty() {
                self.span(
                    part.to_owned(),
                    self.styles.last().copied().unwrap_or_default(),
                );
            }
        }
    }

    /// Start a line with what stands before its text: the quote bars, then
    /// the indentation of the list item it continues. Its wrapped rows keep
    /// both.
    fn start_line_prefix(&mut self) {
        if !self.current.is_empty() {
            return;
        }
        self.start_quote_prefix();
        let quote_columns = self.quote_columns();
        let continuation_indent = match self.list_indent() {
            Some(indent) => {
                let prefix_width = cell_width(&self.current);
                self.span(
                    " ".repeat(indent.saturating_sub(prefix_width)),
                    self.theme.body(),
                );
                indent.max(quote_columns)
            }
            None => quote_columns,
        };
        if continuation_indent > 0 {
            self.current_kind = MarkdownLineKind::Hanging {
                continuation_indent,
                quote_columns,
            };
        }
    }

    fn start_quote_prefix(&mut self) {
        if self.current.is_empty() && self.quote_depth > 0 {
            self.span("> ".repeat(self.quote_depth), self.theme.quote());
        }
    }

    /// Columns the quote bars take.
    fn quote_columns(&self) -> usize {
        2 * self.quote_depth
    }

    /// The column the innermost open list item's text starts at.
    fn list_indent(&self) -> Option<usize> {
        self.lists
            .iter()
            .rev()
            .find_map(|list| list.item_content_indent)
    }

    /// What stands before each row of a code block or table: the quote
    /// bars, then blank columns up to the list item's text it belongs to,
    /// in the border's style so a copy leaves them out as it does the
    /// border. With the columns it takes.
    fn block_prefix(&self) -> (Vec<Span<'static>>, usize) {
        let quote_columns = self.quote_columns();
        let mut prefix = Vec::new();
        if quote_columns > 0 {
            prefix.push(Span::styled(
                "> ".repeat(self.quote_depth),
                self.theme.quote(),
            ));
        }
        let indent = self
            .list_indent()
            .unwrap_or(0)
            .saturating_sub(quote_columns);
        if indent > 0 {
            prefix.push(Span::styled(spaces(indent), self.theme.code_border()));
        }
        (prefix, quote_columns + indent)
    }

    fn span(&mut self, content: String, style: Style) {
        if let Some(link) = self.links.last_mut() {
            link.text.push_str(&content);
        }
        if let Some(last) = self.current.last_mut()
            && last.style == style
        {
            last.content.to_mut().push_str(&content);
        } else {
            self.current.push(Span::styled(content, style));
        }
    }

    fn flush(&mut self) {
        if !self.current.is_empty() {
            self.lines.push(MarkdownLine {
                line: Line::from(std::mem::take(&mut self.current)),
                kind: self.current_kind,
            });
            self.current_kind = MarkdownLineKind::Prose;
        }
    }

    fn finish_code(&mut self) {
        let Some(code) = self.code.take() else {
            return;
        };
        let label = code.language.split_whitespace().next().unwrap_or_default();
        // Highlighting is cached before code-band styling and width-dependent
        // wrapping, so stable entries survive terminal resizes.
        let ordinal = self.code_ordinal;
        self.code_ordinal += 1;
        let highlighted = if code.stable {
            self.stable_highlight(ordinal, label, &code.code)
        } else {
            self.highlighter.highlight(label, &code.code, self.theme)
        };
        // The language only picks the highlighter; it is never displayed.
        match self.theme.code_background() {
            Some(background) => self.finish_banded_code(&highlighted, background),
            None => self.finish_framed_code(&highlighted),
        }
    }

    /// A settled code block's highlighted lines: from the block's own memo,
    /// else highlighted (through the shared cache) and memoized — or, when
    /// deferring and not cached, its plain lines, not memoized.
    fn stable_highlight(
        &mut self,
        ordinal: usize,
        label: &str,
        code: &str,
    ) -> Arc<[Line<'static>]> {
        let Some((memo, highlighter)) = self.block_highlights else {
            return self.highlighter.highlight_stable(label, code, self.theme);
        };
        let theme = self.theme.key();
        let mut memo = memo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = memo.iter().find(|entry| {
            entry.ordinal == ordinal && entry.theme == theme && entry.highlighter == highlighter
        }) {
            return Arc::clone(&entry.lines);
        }
        let lines = if self.defer_highlight {
            match self.highlighter.cached_stable(label, code, self.theme) {
                Some(lines) => lines,
                None => {
                    self.deferred_highlight = true;
                    return plain_code_lines(code).into();
                }
            }
        } else {
            self.highlighter.highlight_stable(label, code, self.theme)
        };
        memo.retain(|entry| entry.ordinal != ordinal);
        memo.push(BlockHighlight {
            ordinal,
            theme,
            highlighter,
            lines: Arc::clone(&lines),
        });
        lines
    }

    /// A tinted band is the block's whole frame: each code row padded so the
    /// band is a solid rectangle across the available width. Each row's left
    /// marker (a space, framing the line number of a multi-line block; blank
    /// on wrapped continuations) carries the code-border style, which is how
    /// copy extraction drops it.
    fn finish_banded_code(&mut self, highlighted: &[Line<'static>], background: Color) {
        let (prefix, quote_width) = self.block_prefix();
        let band = Style::default().bg(background);
        let marker = self.theme.code_border().patch(band);
        let bounded = self.width != usize::from(u16::MAX);
        let number_width = code_number_width(highlighted.len());
        let marker_width = if number_width == 0 {
            1
        } else {
            number_width + 2
        };
        let content_width = self.width.saturating_sub(quote_width + marker_width).max(1);
        let mut rows = Vec::new();
        for (line_index, line) in highlighted.iter().enumerate() {
            for (index, content) in wrap_code_spans(
                expand_tabs_in_spans(line.spans.clone()),
                content_width,
                content_width,
            )
            .into_iter()
            .enumerate()
            {
                let label = match code_line_number(number_width, line_index, index) {
                    label if number_width == 0 => label,
                    std::borrow::Cow::Borrowed(blank) => spaces(blank.len() + 1),
                    std::borrow::Cow::Owned(label) => format!(" {label}").into(),
                };
                let mut spans = vec![Span::styled(label, marker)];
                spans.extend(content.into_iter().map(|mut span| {
                    span.style = span.style.patch(band);
                    span
                }));
                rows.push(spans);
            }
        }
        let band_width = if bounded {
            self.width.saturating_sub(quote_width)
        } else {
            rows.iter()
                .map(|row| row.iter().map(Span::width).sum::<usize>())
                .max()
                .unwrap_or(0)
                + 1
        };
        for mut row in rows {
            let used = row.iter().map(Span::width).sum::<usize>();
            if used < band_width {
                row.push(Span::styled(spaces(band_width - used), band));
            }
            // Outside a quote or list the row starts with its marker: no
            // empty prefix span to keep for every row.
            let spans = if prefix.is_empty() {
                row
            } else {
                let mut spans = prefix.clone();
                spans.extend(row);
                spans
            };
            self.push_code_line(Line::from(spans));
        }
    }

    /// Themes without a band keep the box-drawing frame so code stays
    /// distinct from prose.
    fn finish_framed_code(&mut self, highlighted: &[Line<'static>]) {
        let (prefix, quote_width) = self.block_prefix();
        let border = self.theme.code_border();
        let mut header = prefix.clone();
        header.push(Span::styled("┌─ code".to_owned(), border));
        self.push_code_line(Line::from(header));
        let number_width = code_number_width(highlighted.len());
        let number_columns = if number_width == 0 {
            0
        } else {
            number_width + 1
        };
        let content_width = self
            .width
            .saturating_sub(quote_width + 2 + number_columns)
            .max(1);
        for (line_index, line) in highlighted.iter().enumerate() {
            let line_style = line.style;
            for (index, content) in wrap_code_spans(
                expand_tabs_in_spans(line.spans.clone()),
                content_width,
                content_width,
            )
            .into_iter()
            .enumerate()
            {
                let mut spans = Vec::with_capacity(4 + content.len());
                spans.extend(prefix.iter().cloned());
                spans.push(Span::styled("│ ", border));
                if number_width > 0 {
                    spans.push(Span::styled(
                        code_line_number(number_width, line_index, index),
                        border,
                    ));
                }
                spans.extend(content);
                self.push_code_line(Line::from(spans).style(line_style));
            }
        }
        let mut footer = prefix;
        footer.push(Span::styled("└─".to_owned(), border));
        self.push_code_line(Line::from(footer));
    }

    fn push_code_line(&mut self, line: Line<'static>) {
        self.lines.push(MarkdownLine {
            line,
            kind: MarkdownLineKind::Code,
        });
    }

    /// Render the captured table as a terminal-native grid. Column widths
    /// come from display widths of grapheme-safe cell text; alignment markers
    /// are honored per column. Narrow tables fall back to a stacked
    /// `Header: value` representation rather than unusable slivers.
    fn finish_table(&mut self) {
        let Some(table) = self.table.take() else {
            return;
        };
        let (prefix, prefix_width) = self.block_prefix();
        let available = self.width.saturating_sub(prefix_width).max(1);
        for line in render_table(
            &table.alignments,
            &table.header,
            &table.rows,
            &prefix,
            available,
            self.theme,
        ) {
            self.lines.push(MarkdownLine {
                line,
                kind: MarkdownLineKind::Table,
            });
        }
    }

    fn finish(mut self) -> Vec<MarkdownLine> {
        self.flush();
        if self.lines.is_empty() {
            self.lines.push(MarkdownLine::default());
        }
        self.lines
    }
}

/// `count` spaces, borrowed from one static run when it is long enough:
/// padding fills most code and tool rows, and a long transcript keeps every
/// row it rendered.
pub(crate) fn spaces(count: usize) -> std::borrow::Cow<'static, str> {
    const SPACES: &str = match std::str::from_utf8(&[b' '; 256]) {
        Ok(spaces) => spaces,
        Err(_) => panic!("spaces are UTF-8"),
    };
    match SPACES.get(..count) {
        Some(spaces) => std::borrow::Cow::Borrowed(spaces),
        None => std::borrow::Cow::Owned(" ".repeat(count)),
    }
}

/// Terminal tab stops: every eight columns.
pub(crate) const TAB_WIDTH: usize = 8;

/// Spaces that take a tab at `column` to the next tab stop.
pub(crate) fn tab_advance(column: usize) -> usize {
    TAB_WIDTH - column % TAB_WIDTH
}

/// Expand tabs to the next tab stop, counting columns across spans. Ratatui
/// draws nothing for a tab while unicode-width counts it as one column, so an
/// unexpanded tab both loses its alignment and leaves an unpainted cell at
/// the end of every padded band row.
pub(crate) fn expand_tabs_in_spans(spans: Vec<Span<'static>>) -> Vec<Span<'static>> {
    let mut column = 0;
    spans
        .into_iter()
        .map(|span| {
            if !span.content.contains('\t') {
                column += span.width();
                return span;
            }
            let mut content = String::with_capacity(span.content.len());
            for character in span.content.chars() {
                if character == '\t' {
                    let advance = tab_advance(column);
                    content.extend(std::iter::repeat_n(' ', advance));
                    column += advance;
                } else {
                    content.push(character);
                    column += unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
                }
            }
            Span::styled(content, span.style)
        })
        .collect()
}

/// Digits in a code block's line-number column; zero for a one-line block,
/// which is left unnumbered.
fn code_number_width(line_count: usize) -> usize {
    if line_count < 2 {
        0
    } else {
        line_count.to_string().len()
    }
}

/// The line-number cell of one code row plus its trailing space: the number
/// on a line's first row, blank on its wrapped continuations.
fn code_line_number(
    number_width: usize,
    line_index: usize,
    row_index: usize,
) -> std::borrow::Cow<'static, str> {
    if number_width == 0 {
        spaces(1)
    } else if row_index == 0 {
        format!("{:>number_width$} ", line_index + 1).into()
    } else {
        spaces(number_width + 1)
    }
}

pub(crate) fn wrap_code_spans(
    spans: Vec<Span<'static>>,
    first_width: usize,
    continuation_width: usize,
) -> Vec<Vec<Span<'static>>> {
    let mut lines = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut current_width = 0;
    let mut available = first_width.max(1);

    for span in spans {
        for grapheme in span.content.graphemes(true) {
            let mut grapheme_width = UnicodeWidthStr::width(grapheme);
            if current_width > 0 && current_width + grapheme_width > available {
                lines.push(std::mem::take(&mut current));
                current_width = 0;
                available = continuation_width.max(1);
            }
            let grapheme = if grapheme_width > available {
                grapheme_width = 1;
                "�"
            } else {
                grapheme
            };
            if let Some(last) = current.last_mut()
                && last.style == span.style
            {
                last.content.to_mut().push_str(grapheme);
            } else {
                current.push(Span::styled(grapheme.to_owned(), span.style));
            }
            current_width += grapheme_width;
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    crate::soft_wrap::mark_cut_rows(&mut lines);
    lines
}

mod math;
#[cfg(test)]
mod tests;
