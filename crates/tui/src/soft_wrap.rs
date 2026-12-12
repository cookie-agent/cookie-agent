//! Soft-wrap markers: how a copy joins a row the wrapper broke to the row
//! after it.
//!
//! A wrapper that breaks one source line over several rows closes every row
//! but the last with an empty marker span. It occupies no cells, so drawing
//! skips it, and it survives the gutters, bands, and padding row builders
//! add around it. Copying a selection joins a marked row to the next one
//! instead of starting a new line: with a space where the wrapper dropped
//! whitespace at the break, directly where it cut a word or a code line.
//! Anything after the marker on its row (band padding) is not text.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

/// The modifier every marker removes, which no rendered span removes.
const MARKER: Modifier = Modifier::RAPID_BLINK;

/// The extra modifier a marker for a direct join removes.
const DIRECT: Modifier = Modifier::SLOW_BLINK;

/// How a copy continues a soft-wrapped row on the next one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SoftJoin {
    /// The wrapper dropped whitespace at the break: one space.
    Space,
    /// The wrapper cut inside a word or a code line: nothing.
    Direct,
}

impl SoftJoin {
    fn style(self) -> Style {
        match self {
            Self::Space => Style::new().remove_modifier(MARKER),
            Self::Direct => Style::new().remove_modifier(MARKER.union(DIRECT)),
        }
    }
}

/// The marker span that closes a row continued by `join`.
pub(crate) fn marker(join: SoftJoin) -> Span<'static> {
    Span::styled("", join.style())
}

/// The join `span` marks, if it is a marker. Style patches (band
/// backgrounds, inherited line styles) keep removed modifiers, so a marker
/// stays recognizable after row builders restyle it.
pub(crate) fn marker_join(span: &Span<'_>) -> Option<SoftJoin> {
    if !span.content.is_empty() || !span.style.sub_modifier.contains(MARKER) {
        return None;
    }
    Some(if span.style.sub_modifier.contains(DIRECT) {
        SoftJoin::Direct
    } else {
        SoftJoin::Space
    })
}

/// The join of a soft-wrapped row and the index of its marker span; `None`
/// for a row that ends its source line.
pub(crate) fn row_join(line: &Line<'_>) -> Option<(usize, SoftJoin)> {
    line.spans
        .iter()
        .enumerate()
        .find_map(|(index, span)| marker_join(span).map(|join| (index, join)))
}

/// Close each row but the last of `rows`, the wrapped rows of `source`, with
/// the marker of its break: a space where whitespace of `source` was dropped
/// between the rows, direct otherwise. Rows that do not read as consecutive
/// pieces of `source` (a grapheme cut to an ellipsis) stop the marking, so
/// those rows copy as separate lines.
pub(crate) fn mark_wrapped_rows(source: &str, rows: &mut [Line<'static>]) {
    if rows.len() < 2 {
        return;
    }
    let mut rest = source;
    let last = rows.len() - 1;
    for (index, row) in rows.iter_mut().enumerate() {
        if index > 0 {
            rest = rest.trim_start();
        }
        let mut matched = true;
        for span in &row.spans {
            match rest.strip_prefix(span.content.as_ref()) {
                Some(after) => rest = after,
                None => {
                    matched = false;
                    break;
                }
            }
        }
        if !matched || index == last {
            return;
        }
        // Whitespace the row kept at its end belongs to it; any left before
        // the next row's text is what the wrapper dropped at the break.
        let join = if rest.starts_with(char::is_whitespace) {
            SoftJoin::Space
        } else {
            SoftJoin::Direct
        };
        row.spans.push(marker(join));
    }
}

/// Close each row but the last of `rows`, cut at grapheme boundaries with
/// nothing dropped, with a direct-join marker.
pub(crate) fn mark_cut_rows(rows: &mut [Vec<Span<'static>>]) {
    let count = rows.len();
    for row in rows.iter_mut().take(count.saturating_sub(1)) {
        row.push(marker(SoftJoin::Direct));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(texts: &[&str]) -> Vec<Line<'static>> {
        texts
            .iter()
            .map(|text| Line::from((*text).to_owned()))
            .collect()
    }

    fn joins(rows: &[Line<'_>]) -> Vec<Option<SoftJoin>> {
        rows.iter()
            .map(|row| row_join(row).map(|(_, join)| join))
            .collect()
    }

    #[test]
    fn breaks_at_dropped_whitespace_join_with_a_space_and_cuts_directly() {
        let mut wrapped = rows(&["hello", "world", "abcd", "efgh"]);
        mark_wrapped_rows("hello world abcdefgh", &mut wrapped);
        assert_eq!(
            joins(&wrapped),
            [
                Some(SoftJoin::Space),
                Some(SoftJoin::Space),
                Some(SoftJoin::Direct),
                None
            ]
        );
        assert!(wrapped.iter().all(|row| row.width() <= 5));
    }

    #[test]
    fn rows_that_stop_matching_the_source_stay_separate_lines() {
        let mut wrapped = rows(&["ab", "…", "cd"]);
        mark_wrapped_rows("ab 🦀 cd", &mut wrapped);
        assert_eq!(joins(&wrapped), [Some(SoftJoin::Space), None, None]);
    }

    #[test]
    fn markers_survive_restyling() {
        let mut span = marker(SoftJoin::Direct);
        span.style = Style::new()
            .bg(ratatui::style::Color::Blue)
            .patch(span.style);
        assert_eq!(marker_join(&span), Some(SoftJoin::Direct));
        span.style = span
            .style
            .patch(Style::new().fg(ratatui::style::Color::Red));
        assert_eq!(marker_join(&span), Some(SoftJoin::Direct));
        assert_eq!(marker_join(&Span::raw("")), None);
    }
}
