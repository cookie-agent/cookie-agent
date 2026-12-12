//! LaTeX's own math delimiters in Markdown. Models write formulas between
//! `$…$` and `$$…$$`, which [`crate::markdown_options`] reads as math, and
//! as often between `\(…\)` and `\[…\]`, which CommonMark reads as escaped
//! brackets. [`MathDelimiters`] rewrites the second kind into the first
//! before a parse, so every reader of a reply sees the same math events,
//! and maps the parse's offsets back to the text as written.

use std::ops::Range;

use pulldown_cmark::{Event, Parser, Tag};

/// A text with its `\(…\)` and `\[…\]` formulas rewritten as `$…$` and
/// `$$…$$`, and where each rewrite stands in the text as written.
#[derive(Clone, Debug)]
pub struct MathDelimiters {
    text: String,
    edits: Vec<Edit>,
}

/// One rewritten delimiter: `written` bytes of the original text became
/// `rewritten` bytes of the new one.
#[derive(Clone, Debug)]
struct Edit {
    written: Range<usize>,
    rewritten: Range<usize>,
}

impl MathDelimiters {
    /// `markdown` with its LaTeX delimiters rewritten, or `None` when it has
    /// none to rewrite. A delimiter counts outside code, raw HTML, and
    /// `$` math, when its backslash is not itself escaped and its closing
    /// one follows in the same paragraph with a formula between them.
    #[must_use]
    pub fn rewrite(markdown: &str) -> Option<Self> {
        if !markdown.contains("\\(") && !markdown.contains("\\[") {
            return None;
        }
        let skipped = skipped_ranges(markdown);
        let mut edits = Vec::new();
        let mut text = String::with_capacity(markdown.len());
        let mut copied = 0;
        let mut at = 0;
        while let Some(found) = find_opener(markdown, at, &skipped) {
            let (open, display) = found;
            let close_delimiter = if display { "\\]" } else { "\\)" };
            let body_start = open + 2;
            let Some(close) = find_closer(markdown, body_start, close_delimiter, &skipped) else {
                at = body_start;
                continue;
            };
            let body = &markdown[body_start..close];
            if body.trim().is_empty() {
                at = close + 2;
                continue;
            }
            // Inline math may not start or end with a space: the rewrite
            // takes the spaces inside the delimiters with them.
            let (open_end, close_start) = if display {
                (body_start, close)
            } else {
                (
                    body_start + (body.len() - body.trim_start().len()),
                    close - (body.len() - body.trim_end().len()),
                )
            };
            let marker = if display { "$$" } else { "$" };
            for (written, marker) in [(open..open_end, marker), (close_start..close + 2, marker)] {
                text.push_str(&markdown[copied..written.start]);
                let start = text.len();
                text.push_str(marker);
                edits.push(Edit {
                    rewritten: start..text.len(),
                    written: written.clone(),
                });
                copied = written.end;
            }
            at = close + 2;
        }
        if edits.is_empty() {
            return None;
        }
        text.push_str(&markdown[copied..]);
        Some(Self { text, edits })
    }

    /// The rewritten text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Where byte `offset` of the rewritten text stands in the text as
    /// written; an offset inside a rewritten delimiter maps to its start.
    #[must_use]
    pub fn original_offset(&self, offset: usize) -> usize {
        let index = self
            .edits
            .partition_point(|edit| edit.rewritten.start <= offset);
        let Some(edit) = index.checked_sub(1).map(|index| &self.edits[index]) else {
            return offset;
        };
        if offset < edit.rewritten.end {
            if offset == edit.rewritten.start {
                edit.written.start
            } else {
                edit.written
                    .end
                    .min(edit.written.start + (offset - edit.rewritten.start))
            }
        } else {
            offset - edit.rewritten.end + edit.written.end
        }
    }

    /// [`Self::original_offset`] of both ends of `range`.
    #[must_use]
    pub fn original_range(&self, range: Range<usize>) -> Range<usize> {
        self.original_offset(range.start)..self.original_offset(range.end)
    }
}

/// The ranges of `markdown` where a backslash is not a delimiter: code,
/// raw HTML, and `$` math.
fn skipped_ranges(markdown: &str) -> Vec<Range<usize>> {
    let mut ranges = Parser::new_ext(markdown, crate::markdown_options())
        .into_offset_iter()
        .filter_map(|(event, range)| match event {
            // A container's start spans all of it, to its end or the text's.
            Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock)
            | Event::Code(_)
            | Event::InlineMath(_)
            | Event::DisplayMath(_)
            | Event::Html(_)
            | Event::InlineHtml(_) => Some(range),
            _ => None,
        })
        .collect::<Vec<_>>();
    ranges.sort_by_key(|range| range.start);
    // One range for each run of overlapping ones, such as a block of HTML
    // and its lines.
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

fn is_skipped(offset: usize, skipped: &[Range<usize>]) -> bool {
    let index = skipped.partition_point(|range| range.start <= offset);
    index > 0 && skipped[index - 1].contains(&offset)
}

/// Whether the backslash at `offset` starts an escape: an even number of
/// backslashes come before it.
fn unescaped(markdown: &str, offset: usize) -> bool {
    markdown.as_bytes()[..offset]
        .iter()
        .rev()
        .take_while(|byte| **byte == b'\\')
        .count()
        .is_multiple_of(2)
}

/// The next `\(` or `\[` from `from` on, and whether it opens display
/// math.
fn find_opener(markdown: &str, from: usize, skipped: &[Range<usize>]) -> Option<(usize, bool)> {
    let bytes = markdown.as_bytes();
    let mut at = from;
    while let Some(found) = markdown[at..].find('\\') {
        let offset = at + found;
        at = offset + 1;
        let display = match bytes.get(offset + 1) {
            Some(b'(') => false,
            Some(b'[') => true,
            _ => continue,
        };
        if unescaped(markdown, offset) && !is_skipped(offset, skipped) {
            return Some((offset, display));
        }
    }
    None
}

/// The closing `delimiter` after `from` in the same paragraph: before the
/// next blank line, outside code, and not escaped.
fn find_closer(
    markdown: &str,
    from: usize,
    delimiter: &str,
    skipped: &[Range<usize>],
) -> Option<usize> {
    let paragraph_end = blank_line_after(markdown, from);
    let mut at = from;
    while let Some(found) = markdown[at..paragraph_end].find(delimiter) {
        let offset = at + found;
        if is_skipped(offset, skipped) {
            return None;
        }
        if unescaped(markdown, offset) {
            return Some(offset);
        }
        at = offset + 1;
    }
    None
}

/// The end of the paragraph `from` is in: the start of its next blank line,
/// or the end of the text.
fn blank_line_after(markdown: &str, from: usize) -> usize {
    let mut line_start = match markdown[from..].find('\n') {
        Some(found) => from + found + 1,
        None => return markdown.len(),
    };
    loop {
        let line_end = markdown[line_start..]
            .find('\n')
            .map_or(markdown.len(), |found| line_start + found);
        let line = &markdown[line_start..line_end];
        if line.trim_start_matches(['>', ' ', '\t']).trim().is_empty() {
            return line_start;
        }
        if line_end == markdown.len() {
            return markdown.len();
        }
        line_start = line_end + 1;
    }
}

#[cfg(test)]
mod tests {
    use pulldown_cmark::{Event, Parser};

    use super::MathDelimiters;

    fn math_events(markdown: &str) -> Vec<String> {
        let rewritten = MathDelimiters::rewrite(markdown);
        let text = rewritten.as_ref().map_or(markdown, MathDelimiters::text);
        Parser::new_ext(text, crate::markdown_options())
            .filter_map(|event| match event {
                Event::InlineMath(math) => Some(format!("inline:{math}")),
                Event::DisplayMath(math) => Some(format!("display:{}", math.trim())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn latex_delimiters_read_as_math() {
        assert_eq!(
            math_events("Let \\( x^2 \\) and \\(y\\)."),
            ["inline:x^2", "inline:y"]
        );
        assert_eq!(
            math_events("Then\n\\[\n\\int_0^1 f\n\\]\ndone"),
            ["display:\\int_0^1 f"]
        );
        assert_eq!(math_events("Dollars $a+b$ too"), ["inline:a+b"]);
    }

    #[test]
    fn delimiters_in_code_escapes_or_split_paragraphs_stay_text() {
        assert!(MathDelimiters::rewrite("`\\(x\\)` and\n\n```\n\\[y\\]\n```\n").is_none());
        assert!(MathDelimiters::rewrite("a \\\\(x\\\\) b").is_none());
        assert!(MathDelimiters::rewrite("\\(x\n\ny\\)").is_none());
        assert!(MathDelimiters::rewrite("\\( \\) and \\[x").is_none());
        // A closer inside code ends the search for this opener.
        assert!(MathDelimiters::rewrite("\\(x `\\)`").is_none());
    }

    #[test]
    fn offsets_map_back_to_the_text_as_written() {
        let written = "ab \\( x \\) cd \\[y\\] ef";
        let rewritten = MathDelimiters::rewrite(written).unwrap();
        assert_eq!(rewritten.text(), "ab $x$ cd $$y$$ ef");
        let text = rewritten.text();
        for (needle, original) in [("ab", "ab"), ("cd", "cd"), ("ef", "ef"), ("y", "y")] {
            let at = text.find(needle).unwrap();
            let mapped = rewritten.original_range(at..at + needle.len());
            assert_eq!(&written[mapped], original);
        }
        assert_eq!(rewritten.original_range(0..text.len()), 0..written.len());
        // The opener `$` maps to the start of `\( `, its end to after it.
        let open = text.find('$').unwrap();
        assert_eq!(rewritten.original_range(open..open + 1), 3..6);
    }
}
