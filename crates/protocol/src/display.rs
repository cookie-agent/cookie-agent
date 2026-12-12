//! Structured tool display, as specified in
//! `docs/site/specs/compatibility-v1.md` section 12.
//!
//! Tools describe what happened as typed [`DisplayBlock`]s and clients choose
//! how to render them. Display never enters model history. Tool results
//! carry a block list, live progress carries [`DisplayDelta`]s, and
//! `tool_call_started` carries a [`ToolPresentation`].

use std::{borrow::Cow, fmt::Write as _};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    ArtifactRef, AttachmentName, BoundedDisplayText, CapabilityName, Open, RuntimeId,
    SafeDisplayText, SessionId, human_bytes,
};

/// The serialized size all display blocks of one result share.
pub const DISPLAY_BUDGET_BYTES: usize = 64 * 1024;

/// The first client protocol minor of the current major, which every block
/// kind of this build is part of.
pub const FIRST_STABLE_MINOR: u32 = 0;

/// The client protocol minor that introduced each block kind. The daemon
/// replaces a block whose kind is newer than a client's negotiated minor
/// with a `text` block of its [`DisplayBlock::to_text`] rendering.
pub const DISPLAY_BLOCK_SINCE: &[(&str, u32)] = &[
    ("text", FIRST_STABLE_MINOR),
    ("markdown", FIRST_STABLE_MINOR),
    ("code", FIRST_STABLE_MINOR),
    ("file_excerpt", FIRST_STABLE_MINOR),
    ("diff", FIRST_STABLE_MINOR),
    ("terminal", FIRST_STABLE_MINOR),
    ("key_value", FIRST_STABLE_MINOR),
    ("table", FIRST_STABLE_MINOR),
    ("json", FIRST_STABLE_MINOR),
    ("media", FIRST_STABLE_MINOR),
    ("link", FIRST_STABLE_MINOR),
    ("session_ref", FIRST_STABLE_MINOR),
    ("plan", FIRST_STABLE_MINOR),
    ("asset", FIRST_STABLE_MINOR),
];

/// One typed unit of tool presentation.
///
/// Text fields allow `\n` and `\t` as their only control characters;
/// `terminal` segment text also allows SGR colour sequences. Every line
/// number is a 1-based file line number. `full` is present only on a
/// truncated block and names its complete content; the `omitted_*` members
/// count the whole units a cut left out.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DisplayBlock {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        omitted_lines: Option<u64>,
    },
    /// CommonMark.
    Markdown {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        omitted_lines: Option<u64>,
    },
    Code {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(range(min = 1))]
        start_line: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        omitted_lines: Option<u64>,
    },
    /// Consecutive lines of a file.
    FileExcerpt {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
        #[schemars(range(min = 1))]
        start_line: u64,
        lines: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total_lines: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        omitted_lines: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        full: Option<ArtifactRef>,
    },
    Diff(DiffBlock),
    /// Output of a process.
    Terminal {
        segments: Vec<TerminalSegment>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        omitted_lines: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        full: Option<ArtifactRef>,
    },
    KeyValue {
        entries: Vec<KeyValueEntry>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        omitted_entries: Option<u64>,
    },
    /// Every row has one cell per column.
    Table {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        omitted_rows: Option<u64>,
    },
    Json {
        value: Value,
    },
    Media {
        artifact: ArtifactRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alt: Option<String>,
    },
    Link {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    SessionRef {
        session_id: SessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        short_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    /// A checklist of planned steps, such as an ACP agent's plan (client
    /// protocol 1.17.0). Each update replaces the whole list.
    Plan {
        entries: Vec<PlanEntry>,
    },
    /// An asset shown as a figure (client protocol 1.67.0,
    /// `docs/site/specs/assets.md` section 10).
    Asset(crate::AssetBlock),
}

/// One step of a [`DisplayBlock::Plan`].
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct PlanEntry {
    pub content: String,
    pub status: PlanEntryStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<PlanEntryPriority>,
}

crate::open_enum! {
    /// Where a plan step stands. An unknown status reads as `pending`.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum PlanEntryStatus {
        Pending,
        InProgress,
        Completed,
    }
}

crate::open_enum! {
    /// How much a plan step matters. An unknown priority reads as `medium`.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum PlanEntryPriority {
        High,
        Medium,
        Low,
    }
}

crate::open_enum!(tagged DisplayBlock, tag = "type", tags = [
    "asset",
    "code",
    "diff",
    "file_excerpt",
    "json",
    "key_value",
    "link",
    "markdown",
    "media",
    "plan",
    "session_ref",
    "table",
    "terminal",
    "text",
]);

/// A change to one file, with real file line numbers.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct DiffBlock {
    pub path: String,
    /// The path before a rename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub change: DiffChange,
    /// Empty when the change has no line diff, such as a binary or very
    /// large file; `added` and `removed` still count its lines.
    pub hunks: Vec<DiffHunk>,
    /// Lines added by the whole change, omitted hunks included.
    pub added: u64,
    /// Lines removed by the whole change, omitted hunks included.
    pub removed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted: Option<DiffOmitted>,
    pub as_of: DiffAsOf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full: Option<ArtifactRef>,
}

crate::open_enum! {
    /// How a file changed. An unknown change reads as `modified`.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum DiffChange {
        Created,
        Modified,
        Deleted,
        Renamed,
    }
}

/// Whether a diff shows what a call will do (`prepare`) or what it did
/// (`execute`); the two differ when the file changed in between.
#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffAsOf {
    Prepare,
    Execute,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct DiffOmitted {
    pub hunks: u64,
    pub lines: u64,
}

/// A run of changed lines and their context. `old_lines` counts its
/// `context` and `remove` lines, `new_lines` its `context` and `add` lines.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct DiffHunk {
    pub old_start: u64,
    pub old_lines: u64,
    pub new_start: u64,
    pub new_lines: u64,
    pub lines: Vec<DiffLine>,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct DiffLine {
    pub op: DiffLineOp,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineOp {
    Context,
    Add,
    Remove,
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct TerminalSegment {
    pub stream: TerminalStream,
    /// May contain SGR colour sequences.
    pub text: String,
}

crate::open_enum! {
    /// The stream a terminal segment came from. An unknown stream reads as
    /// `stdout`.
    #[derive(Clone, Copy, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum TerminalStream {
        Stdout,
        Stderr,
    }
}

#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct KeyValueEntry {
    pub key: String,
    pub value: String,
}

/// A display block failed validation.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DisplayBlockError {
    #[error("{0} contains a control character other than newline or tab")]
    ControlCharacter(&'static str),
    #[error("{0} must be at least 1")]
    LineNumber(&'static str),
    #[error("a diff hunk's line counts do not match its lines")]
    HunkCounts,
    #[error("a table row does not have one cell per column")]
    TableShape,
    #[error("an artifact reference is invalid: {0}")]
    Artifact(crate::ContentError),
    #[error("the display exceeds its 64 KiB budget")]
    TooLarge,
    #[error("an asset block's sha256 is not 64 lowercase hexadecimal digits")]
    AssetDigest,
}

impl DisplayBlock {
    /// The block's `type` tag.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Text { .. } => "text",
            Self::Markdown { .. } => "markdown",
            Self::Code { .. } => "code",
            Self::FileExcerpt { .. } => "file_excerpt",
            Self::Diff(_) => "diff",
            Self::Terminal { .. } => "terminal",
            Self::KeyValue { .. } => "key_value",
            Self::Table { .. } => "table",
            Self::Json { .. } => "json",
            Self::Media { .. } => "media",
            Self::Link { .. } => "link",
            Self::SessionRef { .. } => "session_ref",
            Self::Plan { .. } => "plan",
            Self::Asset(_) => "asset",
        }
    }

    /// A `text` block.
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text {
            text: text.into(),
            omitted_lines: None,
        }
    }

    /// A `markdown` block.
    #[must_use]
    pub fn markdown(text: impl Into<String>) -> Self {
        Self::Markdown {
            text: text.into(),
            omitted_lines: None,
        }
    }

    /// A `code` block, in `language` when it is known.
    #[must_use]
    pub fn code(text: impl Into<String>, language: Option<String>) -> Self {
        Self::Code {
            text: text.into(),
            language,
            start_line: None,
            omitted_lines: None,
        }
    }

    /// A `key_value` block of `entries`, in order.
    #[must_use]
    pub fn key_value<K: Into<String>, V: Into<String>>(
        entries: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        Self::KeyValue {
            entries: entries
                .into_iter()
                .map(|(key, value)| KeyValueEntry {
                    key: key.into(),
                    value: value.into(),
                })
                .collect(),
            omitted_entries: None,
        }
    }

    /// Whether a cut left some of the block's units out.
    #[must_use]
    pub fn is_cut(&self) -> bool {
        let some = |omitted: &Option<u64>| omitted.is_some_and(|count| count > 0);
        match self {
            Self::Text { omitted_lines, .. }
            | Self::Markdown { omitted_lines, .. }
            | Self::Code { omitted_lines, .. }
            | Self::FileExcerpt { omitted_lines, .. }
            | Self::Terminal { omitted_lines, .. } => some(omitted_lines),
            Self::Diff(diff) => diff.omitted.is_some_and(|omitted| omitted.hunks > 0),
            Self::KeyValue {
                omitted_entries, ..
            } => some(omitted_entries),
            Self::Table { omitted_rows, .. } => some(omitted_rows),
            Self::Json { .. }
            | Self::Media { .. }
            | Self::Link { .. }
            | Self::SessionRef { .. }
            | Self::Plan { .. }
            | Self::Asset(_) => false,
        }
    }

    /// Sets `full` on a block that has it (`file_excerpt`, `diff`, and
    /// `terminal`); other blocks are left as they are.
    pub fn set_full(&mut self, artifact: ArtifactRef) {
        match self {
            Self::FileExcerpt { full, .. } | Self::Terminal { full, .. } => *full = Some(artifact),
            Self::Diff(diff) => diff.full = Some(artifact),
            _ => {}
        }
    }

    /// The client minor that introduced `kind`, if this build knows it.
    #[must_use]
    pub fn since(kind: &str) -> Option<u32> {
        DISPLAY_BLOCK_SINCE
            .iter()
            .find(|(known, _)| *known == kind)
            .map(|(_, minor)| *minor)
    }

    /// The block as a client at `client_minor` can read it: unchanged, or a
    /// `text` block of its rendering when its kind is newer.
    #[must_use]
    pub fn downgrade(self, client_minor: u32) -> Self {
        let since = Self::since(self.kind());
        self.downgrade_from(since, client_minor)
    }

    fn downgrade_from(self, since: Option<u32>, client_minor: u32) -> Self {
        match since {
            Some(since) if since > client_minor => Self::text(self.to_text()),
            _ => self,
        }
    }

    /// Checks the block as a writer must before sending it.
    pub fn validate(&self) -> Result<(), DisplayBlockError> {
        let text = |value: &str, what| {
            if is_display_safe(value) {
                Ok(())
            } else {
                Err(DisplayBlockError::ControlCharacter(what))
            }
        };
        let optional = |value: &Option<String>, what| {
            value.as_deref().map_or(Ok(()), |value| text(value, what))
        };
        let artifact = |value: Option<&ArtifactRef>| {
            value.map_or(Ok(()), |artifact| {
                artifact.validate().map_err(DisplayBlockError::Artifact)
            })
        };
        match self {
            Self::Text { text: body, .. } | Self::Markdown { text: body, .. } => text(body, "text"),
            Self::Code {
                text: body,
                language,
                start_line,
                ..
            } => {
                if *start_line == Some(0) {
                    return Err(DisplayBlockError::LineNumber("start_line"));
                }
                text(body, "text")?;
                optional(language, "language")
            }
            Self::FileExcerpt {
                path,
                language,
                start_line,
                lines,
                full,
                ..
            } => {
                if *start_line == 0 {
                    return Err(DisplayBlockError::LineNumber("start_line"));
                }
                text(path, "path")?;
                optional(language, "language")?;
                for line in lines {
                    if line.contains('\n') {
                        return Err(DisplayBlockError::ControlCharacter("an excerpt line"));
                    }
                    text(line, "an excerpt line")?;
                }
                artifact(full.as_ref())
            }
            Self::Diff(diff) => {
                text(&diff.path, "path")?;
                optional(&diff.old_path, "old_path")?;
                optional(&diff.language, "language")?;
                for hunk in &diff.hunks {
                    let count = |ops: &[DiffLineOp]| {
                        hunk.lines
                            .iter()
                            .filter(|line| ops.contains(&line.op))
                            .count() as u64
                    };
                    if count(&[DiffLineOp::Context, DiffLineOp::Remove]) != hunk.old_lines
                        || count(&[DiffLineOp::Context, DiffLineOp::Add]) != hunk.new_lines
                    {
                        return Err(DisplayBlockError::HunkCounts);
                    }
                    for line in &hunk.lines {
                        if line.text.contains('\n') {
                            return Err(DisplayBlockError::ControlCharacter("a diff line"));
                        }
                        text(&line.text, "a diff line")?;
                    }
                }
                artifact(diff.full.as_ref())
            }
            Self::Terminal { segments, full, .. } => {
                for segment in segments {
                    if !is_terminal_safe(&segment.text) {
                        return Err(DisplayBlockError::ControlCharacter("terminal text"));
                    }
                }
                artifact(full.as_ref())
            }
            Self::KeyValue { entries, .. } => entries.iter().try_for_each(|entry| {
                text(&entry.key, "a key")?;
                text(&entry.value, "a value")
            }),
            Self::Table { columns, rows, .. } => {
                for column in columns {
                    text(column, "a column")?;
                }
                for row in rows {
                    if row.len() != columns.len() {
                        return Err(DisplayBlockError::TableShape);
                    }
                    for cell in row {
                        text(cell, "a cell")?;
                    }
                }
                Ok(())
            }
            Self::Json { .. } => Ok(()),
            Self::Media {
                artifact: media,
                alt,
            } => {
                artifact(Some(media))?;
                optional(alt, "alt")
            }
            Self::Link { url, label } => {
                text(url, "url")?;
                optional(label, "label")
            }
            Self::SessionRef {
                short_id, label, ..
            } => {
                optional(short_id, "short_id")?;
                optional(label, "label")
            }
            Self::Plan { entries } => {
                for entry in entries {
                    text(&entry.content, "a plan entry")?;
                }
                Ok(())
            }
            Self::Asset(asset) => {
                if asset.title.contains('\n') {
                    return Err(DisplayBlockError::ControlCharacter("an asset title"));
                }
                text(&asset.title, "an asset title")?;
                text(&asset.media_type, "a media type")?;
                if asset.sha256.len() != 64
                    || !asset
                        .sha256
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                {
                    return Err(DisplayBlockError::AssetDigest);
                }
                optional(&asset.filename, "a file name")
            }
        }
    }

    /// Strips every control character and sequence the block may not
    /// carry, as the daemon does with blocks it receives from peers.
    pub fn sanitize(&mut self) {
        fn clean(value: &mut String) {
            if let Cow::Owned(cleaned) = sanitize_display_text(value) {
                *value = cleaned;
            }
        }
        fn clean_line(value: &mut String) {
            clean(value);
            if value.contains('\n') {
                *value = value.replace('\n', " ");
            }
        }
        fn clean_optional(value: &mut Option<String>) {
            if let Some(value) = value {
                clean(value);
            }
        }
        match self {
            Self::Text { text, .. } | Self::Markdown { text, .. } => clean(text),
            Self::Code { text, language, .. } => {
                clean(text);
                clean_optional(language);
            }
            Self::FileExcerpt {
                path,
                language,
                lines,
                ..
            } => {
                clean(path);
                clean_optional(language);
                lines.iter_mut().for_each(clean_line);
            }
            Self::Diff(diff) => {
                clean(&mut diff.path);
                clean_optional(&mut diff.old_path);
                clean_optional(&mut diff.language);
                for hunk in &mut diff.hunks {
                    for line in &mut hunk.lines {
                        clean_line(&mut line.text);
                    }
                }
            }
            Self::Terminal { segments, .. } => {
                for segment in segments {
                    if let Cow::Owned(cleaned) = sanitize_terminal_text(&segment.text) {
                        segment.text = cleaned;
                    }
                }
            }
            Self::KeyValue { entries, .. } => {
                for entry in entries {
                    clean(&mut entry.key);
                    clean(&mut entry.value);
                }
            }
            Self::Table { columns, rows, .. } => {
                columns.iter_mut().for_each(clean);
                rows.iter_mut().flatten().for_each(clean);
            }
            Self::Json { .. } => {}
            Self::Media { alt, .. } => clean_optional(alt),
            Self::Link { url, label } => {
                clean(url);
                clean_optional(label);
            }
            Self::SessionRef {
                short_id, label, ..
            } => {
                clean_optional(short_id);
                clean_optional(label);
            }
            Self::Plan { entries } => {
                for entry in entries {
                    clean(&mut entry.content);
                }
            }
            Self::Asset(asset) => {
                clean_line(&mut asset.title);
                clean_line(&mut asset.media_type);
                if let Some(filename) = &mut asset.filename {
                    clean_line(filename);
                }
            }
        }
    }

    /// The canonical text rendering of the block: what the CLI prints and
    /// what a client older than the block's kind receives instead.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        match self {
            Self::Text {
                text,
                omitted_lines,
            }
            | Self::Markdown {
                text,
                omitted_lines,
            }
            | Self::Code {
                text,
                omitted_lines,
                ..
            } => {
                out.push_str(text);
                omitted_note(&mut out, *omitted_lines, "line");
            }
            Self::FileExcerpt {
                path,
                start_line,
                lines,
                omitted_lines,
                ..
            } => {
                out.push_str(path);
                let last = start_line + lines.len().saturating_sub(1) as u64;
                let width = last.to_string().len();
                for (offset, line) in lines.iter().enumerate() {
                    let number = start_line + offset as u64;
                    let _ = write!(out, "\n{number:>width$}  {line}");
                }
                omitted_note(&mut out, *omitted_lines, "line");
            }
            Self::Diff(diff) => diff_text(diff, &mut out),
            Self::Terminal {
                segments,
                exit_code,
                omitted_lines,
                ..
            } => {
                for segment in segments {
                    out.push_str(&strip_sgr(&segment.text));
                }
                omitted_note(&mut out, *omitted_lines, "line");
                if let Some(code) = exit_code {
                    new_line(&mut out);
                    let _ = write!(out, "[exit code {code}]");
                }
            }
            Self::KeyValue {
                entries,
                omitted_entries,
            } => {
                for entry in entries {
                    new_line(&mut out);
                    let _ = write!(out, "{}: {}", entry.key, entry.value);
                }
                omitted_note(&mut out, *omitted_entries, "entry");
            }
            Self::Table {
                columns,
                rows,
                omitted_rows,
            } => {
                table_text(columns, rows, &mut out);
                omitted_note(&mut out, *omitted_rows, "row");
            }
            Self::Json { value } => {
                out = serde_json::to_string_pretty(value).unwrap_or_default();
            }
            Self::Media { artifact, alt } => {
                let _ = write!(
                    out,
                    "[{}: {}, {}]",
                    artifact.top_level_type(),
                    artifact.display_name(),
                    human_bytes(artifact.byte_length)
                );
                if let Some(alt) = alt {
                    let _ = write!(out, " {alt}");
                }
            }
            Self::Link { url, label } => match label {
                Some(label) => {
                    let _ = write!(out, "{label} <{url}>");
                }
                None => out.push_str(url),
            },
            Self::SessionRef {
                session_id,
                short_id,
                label,
            } => {
                match short_id {
                    Some(short_id) => {
                        let _ = write!(out, "session {short_id}");
                    }
                    None => {
                        let _ = write!(out, "session {session_id}");
                    }
                }
                if let Some(label) = label {
                    let _ = write!(out, ": {label}");
                }
            }
            Self::Plan { entries } => {
                for (index, entry) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push('\n');
                    }
                    let mark = match entry.status {
                        PlanEntryStatus::Completed => "[x]",
                        PlanEntryStatus::InProgress => "[~]",
                        PlanEntryStatus::Pending | PlanEntryStatus::Unknown => "[ ]",
                    };
                    let _ = write!(out, "{mark} {}", entry.content);
                }
            }
            Self::Asset(asset) => out.push_str(&asset.to_text()),
        }
        out
    }

    /// The block cut to at most `limit` serialized bytes, keeping its first
    /// whole units (lines, hunks, entries, or rows) and counting the rest in
    /// its `omitted_*` member. `None` when not even the empty block fits or
    /// the block has no units to cut.
    fn cut_to(&self, limit: usize) -> Option<Self> {
        let units = self.unit_count()?;
        let fits = |kept: usize| {
            let cut = self.keep_units(kept);
            (serialized_len(&cut) <= limit).then_some(cut)
        };
        let mut best = fits(0)?;
        let (mut low, mut high) = (1, units);
        while low <= high {
            let middle = low + (high - low) / 2;
            match fits(middle) {
                Some(cut) => {
                    best = cut;
                    low = middle + 1;
                }
                None => high = middle - 1,
            }
        }
        Some(best)
    }

    fn unit_count(&self) -> Option<usize> {
        match self {
            Self::Text { text, .. } | Self::Markdown { text, .. } | Self::Code { text, .. } => {
                Some(text.split_inclusive('\n').count())
            }
            Self::FileExcerpt { lines, .. } => Some(lines.len()),
            Self::Diff(diff) => Some(diff.hunks.len()),
            Self::Terminal { segments, .. } => Some(
                segments
                    .iter()
                    .map(|segment| segment.text.split_inclusive('\n').count())
                    .sum(),
            ),
            Self::KeyValue { entries, .. } => Some(entries.len()),
            Self::Table { rows, .. } => Some(rows.len()),
            Self::Json { .. }
            | Self::Media { .. }
            | Self::Link { .. }
            | Self::SessionRef { .. }
            | Self::Plan { .. }
            | Self::Asset(_) => None,
        }
    }

    /// The block with only its first `kept` units.
    fn keep_units(&self, kept: usize) -> Self {
        fn omitted(previous: Option<u64>, dropped: usize) -> Option<u64> {
            let total = previous.unwrap_or(0) + dropped as u64;
            (total > 0).then_some(total)
        }
        fn head(text: &str, kept: usize) -> (String, usize) {
            let pieces = text.split_inclusive('\n').collect::<Vec<_>>();
            let kept = kept.min(pieces.len());
            (pieces[..kept].concat(), pieces.len() - kept)
        }
        let mut cut = self.clone();
        match &mut cut {
            Self::Text {
                text,
                omitted_lines,
            }
            | Self::Markdown {
                text,
                omitted_lines,
            }
            | Self::Code {
                text,
                omitted_lines,
                ..
            } => {
                let (kept_text, dropped) = head(text, kept);
                *text = kept_text;
                *omitted_lines = omitted(*omitted_lines, dropped);
            }
            Self::FileExcerpt {
                lines,
                omitted_lines,
                ..
            } => {
                let dropped = lines.len().saturating_sub(kept);
                lines.truncate(kept);
                *omitted_lines = omitted(*omitted_lines, dropped);
            }
            Self::Diff(diff) => {
                let dropped = diff.hunks.split_off(kept.min(diff.hunks.len()));
                if !dropped.is_empty() {
                    let previous = diff.omitted.unwrap_or(DiffOmitted { hunks: 0, lines: 0 });
                    diff.omitted = Some(DiffOmitted {
                        hunks: previous.hunks + dropped.len() as u64,
                        lines: previous.lines
                            + dropped
                                .iter()
                                .map(|hunk| hunk.lines.len() as u64)
                                .sum::<u64>(),
                    });
                }
            }
            Self::Terminal {
                segments,
                omitted_lines,
                ..
            } => {
                let mut remaining = kept;
                let mut dropped = 0;
                segments.retain_mut(|segment| {
                    let (kept_text, segment_dropped) = head(&segment.text, remaining);
                    remaining -= segment.text.split_inclusive('\n').count() - segment_dropped;
                    dropped += segment_dropped;
                    segment.text = kept_text;
                    !segment.text.is_empty()
                });
                *omitted_lines = omitted(*omitted_lines, dropped);
            }
            Self::KeyValue {
                entries,
                omitted_entries,
            } => {
                let dropped = entries.len().saturating_sub(kept);
                entries.truncate(kept);
                *omitted_entries = omitted(*omitted_entries, dropped);
            }
            Self::Table {
                rows, omitted_rows, ..
            } => {
                let dropped = rows.len().saturating_sub(kept);
                rows.truncate(kept);
                *omitted_rows = omitted(*omitted_rows, dropped);
            }
            Self::Json { .. }
            | Self::Media { .. }
            | Self::Link { .. }
            | Self::SessionRef { .. }
            | Self::Plan { .. }
            | Self::Asset(_) => {}
        }
        cut
    }
}

/// The text of several blocks, one after another. Blocks this build does
/// not know render as nothing.
#[must_use]
pub fn display_text(blocks: &[Open<DisplayBlock>]) -> String {
    blocks
        .iter()
        .filter_map(Open::known)
        .map(DisplayBlock::to_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Fits the blocks of one result into `budget` serialized bytes (normally
/// [`DISPLAY_BUDGET_BYTES`]). Blocks that fit stay whole. The first that
/// does not is cut to whole units and marked `omitted`, leaving room for the
/// blocks after it when they fit whole (such as a short status after a long
/// output); each later block is kept, cut, or dropped the same way with what
/// remains. Setting `full` on a cut block is the caller's job, since only it
/// knows where the complete content lives.
#[must_use]
pub fn fit_display_budget(blocks: Vec<DisplayBlock>, budget: usize) -> Vec<DisplayBlock> {
    if serialized_len(&blocks) <= budget {
        return blocks;
    }
    let sizes = blocks.iter().map(serialized_len).collect::<Vec<_>>();
    // `[` and `]`, plus a comma before every block but the first.
    let mut used = 2;
    let mut kept = Vec::with_capacity(blocks.len());
    for (index, block) in blocks.into_iter().enumerate() {
        let separator = usize::from(!kept.is_empty());
        let Some(remaining) = budget.checked_sub(used + separator) else {
            break;
        };
        let block = if sizes[index] <= remaining {
            Some(block)
        } else {
            let later = sizes[index + 1..]
                .iter()
                .map(|size| size.saturating_add(1))
                .fold(0_usize, usize::saturating_add);
            block.cut_to(remaining.checked_sub(later).unwrap_or(remaining))
        };
        if let Some(block) = block {
            used += separator + serialized_len(&block);
            kept.push(block);
        }
    }
    kept
}

/// Builds a sanitized table from the longest prefix of `rows` that fits a
/// single-block display list of `budget` serialized bytes. Rows are pulled
/// lazily, and cells are copied only for the bounded prefix. `None` means not
/// even the columns and an omission count fit.
#[must_use]
pub fn fit_table<'a, const N: usize>(
    columns: [&str; N],
    rows: impl ExactSizeIterator<Item = [&'a str; N]>,
    budget: usize,
) -> Option<DisplayBlock> {
    use crate::event::json_len;

    let columns = columns
        .into_iter()
        .map(|column| sanitize_display_text(column).into_owned())
        .collect();
    let mut block = DisplayBlock::Table {
        columns,
        rows: Vec::new(),
        omitted_rows: None,
    };
    let mut used = json_len(std::slice::from_ref(&block)).ok()?;
    if used > budget {
        return None;
    }
    let DisplayBlock::Table {
        rows: prefix,
        omitted_rows,
        ..
    } = &mut block
    else {
        unreachable!();
    };
    let total = rows.len();
    let omission_bytes = |count: usize| {
        if count == 0 {
            0
        } else {
            ",\"omitted_rows\":".len() + count.ilog10() as usize + 1
        }
    };
    let mut kept = (omission_bytes(total) <= budget - used).then_some(0);
    for row in rows {
        let cells = row.map(sanitize_display_text);
        let size = json_len(cells.as_slice()).ok()? + usize::from(!prefix.is_empty());
        if size > budget - used {
            break;
        }
        used += size;
        prefix.push(cells.into_iter().map(Cow::into_owned).collect());
        // Keep measuring while the bare rows fit: the omission field can
        // shrink, or disappear entirely when the last row fits.
        if omission_bytes(total - prefix.len()) <= budget - used {
            kept = Some(prefix.len());
        }
    }
    let kept = kept?;
    prefix.truncate(kept);
    *omitted_rows = (kept < total).then_some((total - kept) as u64);
    Some(block)
}

/// The display of a text: one `text` block, or nothing for an empty text.
#[must_use]
pub fn text_display(text: impl Into<String>) -> Vec<Open<DisplayBlock>> {
    let text = text.into();
    if text.is_empty() {
        Vec::new()
    } else {
        vec![Open::Known(DisplayBlock::text(text))]
    }
}

/// A result's display as the daemon stores it: every block sanitized,
/// blocks of a kind this build does not know dropped, and the list fit to
/// [`DISPLAY_BUDGET_BYTES`].
#[must_use]
pub fn fit_result_display(blocks: Vec<Open<DisplayBlock>>) -> Vec<Open<DisplayBlock>> {
    let known = blocks
        .into_iter()
        .filter_map(Open::into_known)
        .map(|mut block| {
            block.sanitize();
            block
        })
        .collect();
    fit_display_budget(known, DISPLAY_BUDGET_BYTES)
        .into_iter()
        .map(Open::Known)
        .collect()
}

/// Removes the blocks of a kind this build does not know from `blocks` and
/// returns their tags. A peer sends only the kinds its receiver's version
/// includes, so the daemon drops such a block from a plugin or runtime with
/// a diagnostic (`docs/site/specs/compatibility-v1.md` section 12.4).
pub fn take_unknown_blocks(blocks: &mut Vec<Open<DisplayBlock>>) -> Vec<String> {
    let mut unknown = Vec::new();
    blocks.retain(|block| match block {
        Open::Known(_) => true,
        Open::Unknown { tag, .. } => {
            unknown.push(tag.clone());
            false
        }
    });
    unknown
}

/// What one client receives of display blocks
/// (`docs/site/specs/compatibility-v1.md` section 12.4): a block of a kind
/// newer than the client's negotiated minor becomes a `text` block of its
/// [`DisplayBlock::to_text`] rendering, and a block of a kind this build does
/// not know, which only a log a newer build wrote can hold, is left out. The
/// stored data keeps every block as it was.
#[derive(Clone, Copy, Debug)]
pub struct DisplayAudience {
    client_minor: u32,
    since: fn(&str) -> Option<u32>,
}

impl DisplayAudience {
    /// The audience of a client that negotiated `client`.
    #[must_use]
    pub fn new(client: crate::SemVer) -> Self {
        Self {
            client_minor: client.minor(),
            since: DisplayBlock::since,
        }
    }

    /// An audience whose block kinds were introduced as `since` says, for
    /// tests of kinds newer than every client this build knows.
    #[doc(hidden)]
    #[must_use]
    pub const fn with_since(client_minor: u32, since: fn(&str) -> Option<u32>) -> Self {
        Self {
            client_minor,
            since,
        }
    }

    fn newer(&self, block: &DisplayBlock) -> bool {
        (self.since)(block.kind()).is_some_and(|since| since > self.client_minor)
    }

    /// What the client receives of `blocks`; `None` when that is `blocks`
    /// unchanged, which is the common case and copies nothing.
    #[must_use]
    pub fn blocks(&self, blocks: &[Open<DisplayBlock>]) -> Option<Vec<Open<DisplayBlock>>> {
        let changed = blocks.iter().any(|block| match block {
            Open::Known(block) => self.newer(block),
            Open::Unknown { .. } => true,
        });
        changed.then(|| {
            blocks
                .iter()
                .filter_map(|block| match block {
                    Open::Known(block) => Some(Open::Known(
                        block
                            .clone()
                            .downgrade_from((self.since)(block.kind()), self.client_minor),
                    )),
                    Open::Unknown { .. } => None,
                })
                .collect()
        })
    }
}

/// Checks a display block list as a writer must before storing or sending
/// it: every known block is valid and the list fits [`DISPLAY_BUDGET_BYTES`].
/// Blocks of a kind this build does not know are passed on as they are.
pub fn validate_display(blocks: &[Open<DisplayBlock>]) -> Result<(), DisplayBlockError> {
    for block in blocks.iter().filter_map(Open::known) {
        block.validate()?;
    }
    if serialized_len(blocks) > DISPLAY_BUDGET_BYTES {
        return Err(DisplayBlockError::TooLarge);
    }
    Ok(())
}

fn serialized_len<T: Serialize + ?Sized>(value: &T) -> usize {
    serde_json::to_vec(value).map_or(usize::MAX, |bytes| bytes.len())
}

fn new_line(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn omitted_note(out: &mut String, omitted: Option<u64>, unit: &str) {
    if let Some(count) = omitted.filter(|count| *count > 0) {
        new_line(out);
        let plural = match (count, unit) {
            (1, _) => unit.to_owned(),
            (_, "entry") => "entries".to_owned(),
            _ => format!("{unit}s"),
        };
        let _ = write!(out, "… {count} more {plural}");
    }
}

fn diff_text(diff: &DiffBlock, out: &mut String) {
    let old = diff.old_path.as_deref().unwrap_or(&diff.path);
    let (old, new) = match diff.change {
        DiffChange::Created => ("/dev/null", diff.path.as_str()),
        DiffChange::Deleted => (old, "/dev/null"),
        DiffChange::Modified | DiffChange::Renamed | DiffChange::Unknown => {
            (old, diff.path.as_str())
        }
    };
    if diff.hunks.is_empty() && diff.omitted.is_none() {
        let change = match diff.change {
            DiffChange::Created => "created",
            DiffChange::Deleted => "deleted",
            DiffChange::Renamed => "renamed",
            DiffChange::Modified | DiffChange::Unknown => "modified",
        };
        let _ = write!(
            out,
            "{}: {change} (+{} -{})",
            diff.path, diff.added, diff.removed
        );
        return;
    }
    let _ = write!(out, "--- {old}\n+++ {new}");
    for hunk in &diff.hunks {
        let _ = write!(
            out,
            "\n@@ -{} +{} @@",
            hunk_range(hunk.old_start, hunk.old_lines),
            hunk_range(hunk.new_start, hunk.new_lines)
        );
        for line in &hunk.lines {
            let marker = match line.op {
                DiffLineOp::Context => ' ',
                DiffLineOp::Add => '+',
                DiffLineOp::Remove => '-',
            };
            let _ = write!(out, "\n{marker}{}", line.text);
        }
    }
    if let Some(omitted) = diff.omitted.filter(|omitted| omitted.hunks > 0) {
        let hunks = if omitted.hunks == 1 { "hunk" } else { "hunks" };
        let lines = if omitted.lines == 1 { "line" } else { "lines" };
        let _ = write!(
            out,
            "\n… {} more {hunks} ({} {lines})",
            omitted.hunks, omitted.lines
        );
    }
}

/// A unified diff range: `start,count`, or `start` alone for one line.
fn hunk_range(start: u64, lines: u64) -> String {
    if lines == 1 {
        start.to_string()
    } else {
        format!("{start},{lines}")
    }
}

fn table_text(columns: &[String], rows: &[Vec<String>], out: &mut String) {
    let width = |text: &str| text.chars().count();
    let mut widths = columns
        .iter()
        .map(|column| width(column))
        .collect::<Vec<_>>();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            if let Some(column) = widths.get_mut(index) {
                *column = (*column).max(width(cell));
            }
        }
    }
    let line = |cells: &mut dyn Iterator<Item = &str>, out: &mut String| {
        new_line(out);
        let mut text = String::new();
        for (index, cell) in cells.enumerate() {
            if index > 0 {
                text.push_str("  ");
            }
            let pad = widths
                .get(index)
                .copied()
                .unwrap_or(0)
                .saturating_sub(width(cell));
            text.push_str(cell);
            text.extend(std::iter::repeat_n(' ', pad));
        }
        out.push_str(text.trim_end());
    };
    line(&mut columns.iter().map(String::as_str), out);
    let rules = widths
        .iter()
        .map(|width| "-".repeat(*width))
        .collect::<Vec<_>>();
    line(&mut rules.iter().map(String::as_str), out);
    for row in rows {
        line(&mut row.iter().map(String::as_str), out);
    }
}

/// Whether `text` has no control characters but newline and tab.
#[must_use]
pub fn is_display_safe(text: &str) -> bool {
    !text
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
}

/// Whether `text` is display-safe apart from SGR colour sequences.
#[must_use]
pub fn is_terminal_safe(text: &str) -> bool {
    matches!(sanitize_terminal_text(text), Cow::Borrowed(_))
}

/// `text` without escape sequences or control characters other than
/// newline and tab.
#[must_use]
pub fn sanitize_display_text(text: &str) -> Cow<'_, str> {
    sanitize(text)
}

/// Like [`sanitize_display_text`], but SGR colour sequences
/// (`ESC [ <params> m`) are kept, and a carriage return followed by more of
/// its line erases what the line showed before it, as a terminal redrawing
/// a progress bar does. Output that arrives in pieces keeps that across
/// pieces with a [`TerminalSanitizer`].
#[must_use]
pub fn sanitize_terminal_text(text: &str) -> Cow<'_, str> {
    TerminalSanitizer::default().sanitize(text).1
}

/// Sanitizes terminal output that arrives in pieces, as
/// [`sanitize_terminal_text`] does, carrying a carriage return at the end of
/// one piece over to the next.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TerminalSanitizer {
    /// The last piece's open line ended in a carriage return: the next
    /// character of the line erases it.
    carriage_return: bool,
}

impl TerminalSanitizer {
    /// `piece` sanitized for a terminal block, and whether it erases the
    /// open line of the pieces before it (see [`erase_open_line`]) before
    /// its text is appended.
    pub fn sanitize<'a>(&mut self, piece: &'a str) -> (bool, Cow<'a, str>) {
        let unsafe_character =
            |character: char| character.is_control() && !matches!(character, '\n' | '\t');
        let Some(first) = piece.find(unsafe_character) else {
            let erases = self.carriage_return && !piece.is_empty() && !piece.starts_with('\n');
            if !piece.is_empty() {
                self.carriage_return = false;
            }
            return (erases, Cow::Borrowed(piece));
        };
        let mut out = String::with_capacity(piece.len());
        out.push_str(&piece[..first]);
        let mut line_start = piece[..first].rfind('\n').map_or(0, |index| index + 1);
        let mut first_line = line_start == 0;
        // A clean start of the piece ends a carriage return of the last
        // one: a newline keeps the open line, anything else redraws it.
        let mut erases = self.carriage_return && first > 0 && !piece.starts_with('\n');
        let mut carriage_return = self.carriage_return && first == 0;
        let mut changed = false;
        let mut rest = &piece[first..];
        while let Some(character) = rest.chars().next() {
            if character == '\u{1b}' {
                let length = escape_length(rest);
                let sequence = &rest[..length];
                if is_sgr(sequence) {
                    out.push_str(sequence);
                } else {
                    changed = true;
                }
                rest = &rest[length..];
                continue;
            }
            rest = &rest[character.len_utf8()..];
            match character {
                '\n' => {
                    out.push('\n');
                    line_start = out.len();
                    first_line = false;
                    carriage_return = false;
                }
                '\r' => {
                    carriage_return = true;
                    changed = true;
                }
                character if unsafe_character(character) => changed = true,
                character => {
                    if carriage_return {
                        let kept = sgr_sequences(&out[line_start..]);
                        out.truncate(line_start);
                        out.push_str(&kept);
                        erases |= first_line;
                        carriage_return = false;
                    }
                    out.push(character);
                }
            }
        }
        self.carriage_return = carriage_return;
        if changed {
            (erases, Cow::Owned(out))
        } else {
            (erases, Cow::Borrowed(piece))
        }
    }
}

/// Erases the open line of sanitized terminal text, the text after its
/// last newline, keeping the line's SGR sequences so that what follows
/// keeps its colour. Returns whether the line showed anything.
pub fn erase_open_line(text: &mut String) -> bool {
    let start = text.rfind('\n').map_or(0, |index| index + 1);
    let kept = sgr_sequences(&text[start..]);
    let shown = text.len() - start > kept.len();
    text.truncate(start);
    text.push_str(&kept);
    shown
}

/// The SGR sequences of sanitized terminal text, in order.
fn sgr_sequences(text: &str) -> String {
    let mut kept = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('\u{1b}') {
        let length = escape_length(&rest[start..]);
        kept.push_str(&rest[start..start + length]);
        rest = &rest[start + length..];
    }
    kept
}

/// `text` with its SGR colour sequences removed, for plain-text output of
/// terminal segments.
#[must_use]
pub fn strip_sgr(text: &str) -> Cow<'_, str> {
    sanitize(text)
}

/// `text` without escape sequences or control characters other than
/// newline and tab, for display text.
fn sanitize(text: &str) -> Cow<'_, str> {
    let unsafe_character =
        |character: char| character.is_control() && !matches!(character, '\n' | '\t');
    let Some(first) = text.find(unsafe_character) else {
        return Cow::Borrowed(text);
    };
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..first]);
    let mut rest = &text[first..];
    let mut changed = false;
    while let Some(character) = rest.chars().next() {
        if character != '\u{1b}' {
            if unsafe_character(character) {
                changed = true;
            } else {
                out.push(character);
            }
            rest = &rest[character.len_utf8()..];
            continue;
        }
        rest = &rest[escape_length(rest)..];
        changed = true;
    }
    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(text)
    }
}

/// The byte length of the escape sequence at the start of `text`, which
/// starts with `ESC`: a CSI sequence through its final byte, an OSC, DCS,
/// SOS, PM, or APC string through its terminator, or `ESC` and one
/// character. An unterminated sequence runs to the end of `text`.
fn escape_length(text: &str) -> usize {
    let bytes = text.as_bytes();
    match bytes.get(1) {
        None => 1,
        // Parameter and intermediate bytes, then one final byte.
        Some(b'[') => bytes
            .iter()
            .skip(2)
            .position(|byte| !(0x20..=0x3f).contains(byte))
            .map_or(bytes.len(), |end| {
                let end = end + 2;
                if (0x40..=0x7e).contains(&bytes[end]) {
                    end + 1
                } else {
                    end
                }
            }),
        Some(b']' | b'P' | b'X' | b'^' | b'_') => {
            let mut index = 2;
            while index < bytes.len() {
                match bytes[index] {
                    0x07 => return index + 1,
                    0x1b if bytes.get(index + 1) == Some(&b'\\') => return index + 2,
                    _ => index += 1,
                }
            }
            bytes.len()
        }
        Some(_) => 1 + text[1..].chars().next().map_or(0, char::len_utf8),
    }
}

/// Whether `sequence` is exactly `ESC [ <digits and ;> m`.
fn is_sgr(sequence: &str) -> bool {
    sequence
        .strip_prefix("\u{1b}[")
        .and_then(|rest| rest.strip_suffix('m'))
        .is_some_and(|parameters| {
            parameters
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b';' | b':'))
        })
}

/// A change to the live display of an executing call.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DisplayDelta {
    /// Appends `text` to block `index`, which is a `text` or `terminal`
    /// block. A terminal append extends the last segment when it is of
    /// `stream` (default `stdout`), or starts a new segment. An append to the
    /// index just past the list creates the block: a `terminal` block when
    /// the append names a stream, a `text` block otherwise.
    Append {
        index: u32,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stream: Option<TerminalStream>,
    },
    /// Replaces the whole live list.
    Replace { blocks: Vec<Open<DisplayBlock>> },
}

crate::open_enum!(tagged DisplayDelta, tag = "type", tags = [
    "append",
    "replace",
]);

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DisplayDeltaError {
    #[error("the delta names block {0}, which does not exist")]
    NoSuchBlock(u32),
    #[error("block {0} is neither a text nor a terminal block")]
    NotAppendable(u32),
    #[error("a stream applies to terminal blocks only")]
    StreamOnText,
}

impl DisplayDelta {
    /// Applies the delta to the live display `blocks`.
    pub fn apply(self, blocks: &mut Vec<Open<DisplayBlock>>) -> Result<(), DisplayDeltaError> {
        match self {
            Self::Replace {
                blocks: replacement,
            } => {
                *blocks = replacement;
                Ok(())
            }
            Self::Append {
                index,
                text,
                stream,
            } => {
                if index as usize == blocks.len() {
                    blocks.push(Open::Known(match stream {
                        Some(stream) => DisplayBlock::Terminal {
                            segments: vec![TerminalSegment { stream, text }],
                            exit_code: None,
                            omitted_lines: None,
                            full: None,
                        },
                        None => DisplayBlock::text(text),
                    }));
                    return Ok(());
                }
                let block = blocks
                    .get_mut(index as usize)
                    .ok_or(DisplayDeltaError::NoSuchBlock(index))?;
                match block {
                    Open::Known(DisplayBlock::Text { text: body, .. }) => {
                        if stream.is_some() {
                            return Err(DisplayDeltaError::StreamOnText);
                        }
                        body.push_str(&text);
                    }
                    Open::Known(DisplayBlock::Terminal { segments, .. }) => {
                        let stream = stream.unwrap_or(TerminalStream::Stdout);
                        match segments.last_mut() {
                            Some(last) if last.stream == stream => last.text.push_str(&text),
                            _ => segments.push(TerminalSegment { stream, text }),
                        }
                    }
                    _ => return Err(DisplayDeltaError::NotAppendable(index)),
                }
                Ok(())
            }
        }
    }
}

impl DisplayDelta {
    /// The largest `append` text one delta carries.
    pub const MAX_APPEND_BYTES: usize = crate::SafeDisplayText::MAX_BYTES;

    /// An append of `text` to the `text` block at `index`.
    #[must_use]
    pub fn append(index: u32, text: impl Into<String>) -> Self {
        Self::Append {
            index,
            text: text.into(),
            stream: None,
        }
    }

    /// The text of an append.
    #[must_use]
    pub fn append_text(&self) -> Option<&str> {
        match self {
            Self::Append { text, .. } => Some(text),
            Self::Replace { .. } => None,
        }
    }

    /// Checks the delta as a writer must before sending it: an append's text
    /// is display-safe (terminal-safe when it names a stream) and at most
    /// [`Self::MAX_APPEND_BYTES`], and a replacement is a valid display.
    pub fn validate(&self) -> Result<(), DisplayBlockError> {
        match self {
            Self::Append { text, stream, .. } => {
                let safe = if stream.is_some() {
                    is_terminal_safe(text)
                } else {
                    is_display_safe(text)
                };
                if !safe {
                    return Err(DisplayBlockError::ControlCharacter("append text"));
                }
                if text.len() > Self::MAX_APPEND_BYTES {
                    return Err(DisplayBlockError::TooLarge);
                }
                Ok(())
            }
            Self::Replace { blocks } => validate_display(blocks),
        }
    }
}

/// The live display of an executing call, as every reader of its progress
/// keeps it. Its deltas share one budget of [`DISPLAY_BUDGET_BYTES`]: an
/// append costs its text's bytes and a replacement its serialized size, so
/// the live display stays bounded however long the call runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveDisplay {
    blocks: Vec<Open<DisplayBlock>>,
    used: usize,
}

impl LiveDisplay {
    #[must_use]
    pub fn blocks(&self) -> &[Open<DisplayBlock>] {
        &self.blocks
    }

    #[must_use]
    pub fn into_blocks(self) -> Vec<Open<DisplayBlock>> {
        self.blocks
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }

    /// Applies `delta` cut to what remains of the budget, and returns the
    /// delta as applied: an append keeps the head of its text that fits, on
    /// a character boundary, and a replacement is fit to the room left.
    /// `None` when nothing of the delta fits. A delta that does not apply
    /// changes nothing.
    pub fn admit(
        &mut self,
        delta: DisplayDelta,
    ) -> Result<Option<DisplayDelta>, DisplayDeltaError> {
        let room = DISPLAY_BUDGET_BYTES.saturating_sub(self.used);
        let (delta, cost) = match delta {
            DisplayDelta::Append {
                index,
                mut text,
                stream,
            } => {
                let mut end = text.len().min(room);
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
                if text.is_empty() {
                    return Ok(None);
                }
                let cost = text.len();
                (
                    DisplayDelta::Append {
                        index,
                        text,
                        stream,
                    },
                    cost,
                )
            }
            DisplayDelta::Replace { blocks } => {
                let blocks = if serialized_len(&blocks) <= room {
                    blocks
                } else {
                    fit_display_budget(
                        blocks.into_iter().filter_map(Open::into_known).collect(),
                        room,
                    )
                    .into_iter()
                    .map(Open::Known)
                    .collect()
                };
                let cost = serialized_len(&blocks);
                if cost > room {
                    return Ok(None);
                }
                (DisplayDelta::Replace { blocks }, cost)
            }
        };
        delta.clone().apply(&mut self.blocks)?;
        self.used += cost;
        Ok(Some(delta))
    }
}

crate::snake_label!(
    /// What a tool is for, used only for icons and grouping. The daemon never
    /// branches on it, and a client renders a hint it does not know as
    /// [`ToolHint::GENERIC`].
    ToolHint,
    "tool hint",
    "What a tool is for, such as `file_edit`."
);

impl ToolHint {
    pub const SHELL: &'static str = "shell";
    pub const FILE_READ: &'static str = "file_read";
    pub const FILE_WRITE: &'static str = "file_write";
    pub const FILE_EDIT: &'static str = "file_edit";
    pub const FETCH: &'static str = "fetch";
    pub const SEARCH: &'static str = "search";
    pub const DELEGATE: &'static str = "delegate";
    pub const MESSAGE: &'static str = "message";
    pub const SKILL: &'static str = "skill";
    pub const GOAL: &'static str = "goal";
    /// A call that shows the user something, such as an asset: clients
    /// keep it outside folded work and open (client protocol 1.67.0).
    pub const FIGURE: &'static str = "figure";
    pub const GENERIC: &'static str = "generic";
    /// Every documented hint.
    pub const DOCUMENTED: &'static [&'static str] = &[
        Self::SHELL,
        Self::FILE_READ,
        Self::FILE_WRITE,
        Self::FILE_EDIT,
        Self::FETCH,
        Self::SEARCH,
        Self::DELEGATE,
        Self::MESSAGE,
        Self::SKILL,
        Self::GOAL,
        Self::FIGURE,
        Self::GENERIC,
    ];

    /// The hint as a client renders it: itself when documented, `generic`
    /// otherwise.
    #[must_use]
    pub fn rendered(&self) -> &str {
        if Self::DOCUMENTED.contains(&self.as_str()) {
            self.as_str()
        } else {
            Self::GENERIC
        }
    }
}

/// Where a published tool comes from.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolSource {
    /// The daemon's base layer.
    Base,
    Runtime {
        runtime_id: RuntimeId,
        attachment: AttachmentName,
        capability: CapabilityName,
    },
    Plugin {
        plugin: String,
    },
    Mcp {
        server: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        runtime_id: Option<RuntimeId>,
    },
    /// An ACP agent's own tool, which the agent runs and reports (client
    /// protocol 1.17.0; `docs/site/specs/acp-agents.md` section 6).
    Acp {
        agent: crate::AgentId,
        runtime_id: RuntimeId,
    },
}

crate::open_enum!(tagged ToolSource, tag = "type", tags = [
    "acp",
    "base",
    "mcp",
    "plugin",
    "runtime",
]);

/// The tool a call goes to, as the daemon knows it.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
pub struct ToolIdentity {
    /// The name its source knows the tool by.
    pub name: String,
    /// The name the model sees.
    pub published_name: String,
    /// Absent when the call names no tool the session offers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Open<ToolSource>>,
}

/// The presentation a runtime or plugin supplies from prepare.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct PreparedPresentation {
    pub title: SafeDisplayText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<ToolHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_argument: Option<BoundedDisplayText>,
    /// The call's arguments; clients fall back to the raw model arguments
    /// when it is empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<Open<DisplayBlock>>,
    /// What the call will do, such as a diff as of prepare.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preview: Vec<Open<DisplayBlock>>,
}

impl PreparedPresentation {
    /// A presentation of a title and a primary argument, with no hint,
    /// arguments, or preview.
    #[must_use]
    pub const fn new(title: SafeDisplayText, primary_argument: Option<BoundedDisplayText>) -> Self {
        Self {
            title,
            hint: None,
            primary_argument,
            arguments: Vec::new(),
            preview: Vec::new(),
        }
    }

    /// The presentation with `hint`; a label that is not a valid hint is
    /// left out.
    #[must_use]
    pub fn with_hint(mut self, hint: &str) -> Self {
        self.hint = ToolHint::new(hint).ok();
        self
    }

    /// The presentation with `blocks` added to its arguments.
    #[must_use]
    pub fn with_arguments(mut self, blocks: impl IntoIterator<Item = DisplayBlock>) -> Self {
        self.arguments.extend(blocks.into_iter().map(Open::Known));
        self
    }

    /// The presentation with `blocks` added to its preview.
    #[must_use]
    pub fn with_preview(mut self, blocks: impl IntoIterator<Item = DisplayBlock>) -> Self {
        self.preview.extend(blocks.into_iter().map(Open::Known));
        self
    }

    /// Fits its arguments and preview as the daemon fits a result's display
    /// ([`fit_result_display`]), each list within the display budget, and
    /// returns the tags of the blocks it dropped for being of a kind this
    /// build does not know.
    pub fn fit(&mut self) -> Vec<String> {
        let mut unknown = take_unknown_blocks(&mut self.arguments);
        unknown.extend(take_unknown_blocks(&mut self.preview));
        self.arguments = fit_result_display(std::mem::take(&mut self.arguments));
        self.preview = fit_result_display(std::mem::take(&mut self.preview));
        unknown
    }
}

/// How clients show a tool call: the prepared presentation and the tool the
/// daemon resolved.
#[derive(Clone, Debug, Deserialize, JsonSchema, PartialEq, Serialize)]
pub struct ToolPresentation {
    pub title: SafeDisplayText,
    /// What the tool is for, for icons and grouping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<ToolHint>,
    pub tool: ToolIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_argument: Option<BoundedDisplayText>,
    /// The call's arguments; clients fall back to the raw model arguments
    /// when it is empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<Open<DisplayBlock>>,
    /// What the call will do, such as a diff as of prepare.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preview: Vec<Open<DisplayBlock>>,
}

impl ToolPresentation {
    #[must_use]
    pub fn new(prepared: PreparedPresentation, tool: ToolIdentity) -> Self {
        let PreparedPresentation {
            title,
            hint,
            primary_argument,
            arguments,
            preview,
        } = prepared;
        Self {
            title,
            hint,
            tool,
            primary_argument,
            arguments,
            preview,
        }
    }

    /// Checks the presentation as a writer must before storing it.
    pub fn validate(&self) -> Result<(), DisplayBlockError> {
        validate_display(&self.arguments)?;
        validate_display(&self.preview)
    }
}

#[cfg(test)]
#[path = "display_tests.rs"]
mod tests;
