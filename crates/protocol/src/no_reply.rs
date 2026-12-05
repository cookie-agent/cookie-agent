//! Silent replies (`docs/site/specs/silent-replies.md`): an agent ends a turn
//! with nothing for the user by writing `<no_reply/>`.
//!
//! [`parse`] is the one reading of whether a message is silent, which the
//! engine and every client share.

/// The tag's name, as a prefix a streaming text may start with.
pub const OPEN: &str = "<no_reply";

/// A silent message: what it says only when its row is opened.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NoReply<'a> {
    /// The note: the text inside `<no_reply>…</no_reply>`, or before a
    /// closing `<no_reply/>` line, trimmed; `None` when there is none.
    pub note: Option<&'a str>,
}

/// Whether `text` is silent, and its note: the whole text, trimmed, is
/// `<no_reply/>` or `<no_reply>note</no_reply>`, or its last nonblank line
/// is `<no_reply/>`, the text before it the note. A text with an
/// `<attach …/>` tag is never silent, nor one whose closing tag sits in an
/// open code fence.
#[must_use]
pub fn parse(text: &str) -> Option<NoReply<'_>> {
    if !text.contains(OPEN) {
        return None;
    }
    let trimmed = text.trim();
    let silent = if self_closing(trimmed) {
        Some(NoReply { note: None })
    } else if let Some(inner) = trimmed
        .strip_prefix("<no_reply>")
        .and_then(|rest| rest.strip_suffix("</no_reply>"))
        .filter(|inner| !inner.contains("</no_reply>"))
    {
        Some(NoReply { note: note(inner) })
    } else {
        let (before, last) = trimmed.rsplit_once('\n')?;
        (self_closing(last.trim()) && !open_fence(before)).then(|| NoReply { note: note(before) })
    }?;
    crate::attach_tags(text).is_empty().then_some(silent)
}

/// Whether `text`, a streaming text part so far, may still turn out to be
/// a whole-message silent reply: it starts with the tag, or is a prefix of
/// it. A client shows it as a live silent row rather than as text, so the
/// tag never flashes as text. Empty text is not yet either.
#[must_use]
pub fn may_be_silent(text: &str) -> bool {
    let start = text.trim_start();
    !start.is_empty() && (OPEN.starts_with(start) || start.starts_with(OPEN))
}

fn self_closing(text: &str) -> bool {
    matches!(text, "<no_reply/>" | "<no_reply />")
}

fn note(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty()).then_some(text)
}

/// Whether `text` ends inside a fenced code block: it has an odd number of
/// lines that open or close a fence.
fn open_fence(text: &str) -> bool {
    text.lines()
        .filter(|line| {
            let line = line.trim_start();
            line.starts_with("```") || line.starts_with("~~~")
        })
        .count()
        % 2
        == 1
}
