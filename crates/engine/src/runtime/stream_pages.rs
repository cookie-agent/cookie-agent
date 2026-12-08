//! A page of each named output stream, with one shared byte budget.

use std::fmt::Write as _;

use cookie_agent_runtime_api::text_tools::{
    LineRequest, LineWindow, MAX_PAGE_BYTES, NumberedPage, counted,
};
use serde::Serialize;

use crate::ToolError;

pub(super) struct StreamInput<T> {
    pub name: String,
    /// Count the readable text, not the original output before any capture cap.
    pub total_lines: usize,
    /// Absent for a stream that an old manifest did not store.
    pub source: Option<T>,
}

#[derive(Debug)]
pub(crate) struct StreamPages {
    pub(crate) text: String,
    pub(crate) streams: Vec<StreamWindow>,
}

#[derive(Debug, Serialize)]
pub(crate) struct StreamWindow {
    stream: String,
    offset: usize,
    total_lines: usize,
    next_offset: Option<usize>,
}

impl StreamPages {
    pub(super) fn line_counts(&self) -> String {
        line_counts(
            self.streams
                .iter()
                .map(|stream| (Some(stream.stream.as_str()), stream.total_lines)),
        )
    }
}

pub(super) fn line_counts<'a>(
    counts: impl IntoIterator<Item = (Option<&'a str>, usize)>,
) -> String {
    counts
        .into_iter()
        .map(|(name, lines)| {
            let digits = lines.to_string();
            let mut text = name.map_or_else(String::new, |name| format!("{name} "));
            for (index, digit) in digits.chars().enumerate() {
                if index != 0 && (digits.len() - index).is_multiple_of(3) {
                    text.push(',');
                }
                text.push(digit);
            }
            text.push_str(if lines == 1 { " line" } else { " lines" });
            text
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn not_stored(name: &str, count: usize) -> String {
    format!(
        "[{name}: {}, not stored; shown in full in the call's result]",
        counted(count, "line")
    )
}

pub(super) fn read_stream_pages<T>(
    inputs: Vec<StreamInput<T>>,
    request: LineRequest,
    label: &str,
    mut read: impl FnMut(T, LineWindow, usize) -> Result<NumberedPage, ToolError>,
) -> Result<StreamPages, ToolError> {
    let longest = inputs
        .iter()
        .map(|input| input.total_lines)
        .max()
        .unwrap_or(0);
    request
        .resolve(longest)
        .check_in_range(longest, "line", label)?;
    let mut remaining = inputs
        .iter()
        .filter(|input| {
            input.source.is_some() && request.resolve(input.total_lines).offset <= input.total_lines
        })
        .count();
    let mut budget = MAX_PAGE_BYTES;
    let mut text = String::new();
    let mut streams = Vec::with_capacity(inputs.len());
    for input in inputs {
        if !text.is_empty() {
            text.push_str(if text.ends_with('\n') { "\n" } else { "\n\n" });
        }
        let StreamInput {
            name,
            total_lines,
            source,
        } = input;
        let window = request.resolve(total_lines);
        let offset = window.offset;
        writeln!(text, "[{name}]").unwrap();
        let mut next_offset = None;
        match source {
            None => text.push_str(&not_stored(&name, total_lines)),
            Some(_) if offset > 1 && offset > total_lines => {
                write!(
                    text,
                    "[{name}: {}, all before offset {offset}]",
                    counted(total_lines, "line")
                )
                .unwrap();
            }
            Some(_) if total_lines == 0 => text.push_str("(empty)"),
            Some(source) => {
                let page = read(source, window, budget / remaining)?;
                remaining -= 1;
                budget -= page.text.len();
                next_offset = page.next_offset;
                text.push_str(&page.text);
                if let Some(marker) = page.continuation() {
                    text.push_str(&marker.replacen(
                        "continue with ",
                        &format!("continue with stream=\"{name}\", "),
                        1,
                    ));
                }
            }
        }
        streams.push(StreamWindow {
            stream: name,
            offset,
            total_lines,
            next_offset,
        });
    }
    Ok(StreamPages { text, streams })
}
