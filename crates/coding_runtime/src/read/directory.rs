use std::path::Path;

use cookie_agent_protocol::{DISPLAY_BUDGET_BYTES, Open, PersistedToolResult, fit_table};
use cookie_agent_runtime_api::{
    ToolError,
    text_tools::{LineRequest, LineWindow, MAX_PAGE_BYTES},
};

use super::directory_page;

const OPEN_PATH: &str = "<path>";
const OPEN_ENTRIES: &str = "</path>\n<type>directory</type>\n<entries>\n";
const CLOSE_ENTRIES: &str = "</entries>";

fn entry_bytes((name, directory): &(String, bool)) -> usize {
    name.len() + usize::from(*directory) + 1 // slash (for folders) and newline
}

pub(super) fn result(
    path: &Path,
    entries: &[(String, bool)],
    request: LineRequest,
) -> Result<PersistedToolResult, ToolError> {
    let total = entries.len();
    let target = path.to_string_lossy();
    let window = request.resolve(total);
    window.check_in_range(total, "entry", &target)?;
    let too_large =
        || ToolError::resource_limit("directory page cannot fit the read output byte budget");
    let body_limit = MAX_PAGE_BYTES - CLOSE_ENTRIES.len();
    if target.len() > body_limit - OPEN_PATH.len() - OPEN_ENTRIES.len() {
        return Err(too_large());
    }

    let start = window.first_index();
    let mut output = format!("{OPEN_PATH}{target}{OPEN_ENTRIES}");
    let mut shown = 0;
    for entry @ (name, directory) in directory_page(entries, window) {
        if entry_bytes(entry) > body_limit - output.len() {
            break;
        }
        output.push_str(name);
        if *directory {
            output.push('/');
        }
        output.push('\n');
        shown += 1;
    }

    // A complete page needs no marker. Otherwise trim just enough whole
    // entries for the actual footer, including both of its counts.
    let marker = loop {
        let marker = LineWindow {
            limit: shown,
            ..window
        }
        .remaining_marker(total, "entry");
        // Leave a byte for the newline before the marker.
        if marker
            .as_ref()
            .is_none_or(|marker| marker.len() < body_limit - output.len())
        {
            break marker;
        }
        if shown == 0 {
            return Err(too_large());
        }
        shown -= 1;
        output.truncate(output.len() - entry_bytes(&entries[start + shown]));
    };
    // Don't return a continuation that would retry the same offset forever.
    if shown == 0 && total != 0 {
        return Err(too_large());
    }
    output.push_str(CLOSE_ENTRIES);
    let end = start + shown;
    let next_offset = marker.map(|marker| {
        output.push('\n');
        output.push_str(&marker);
        end + 1
    });

    // The table previews this model page, not later pages. Only its own
    // byte cut counts as omitted rows; next_offset tracks the model page.
    let rows = entries[start..end]
        .iter()
        .map(|(name, directory)| [name.as_str(), if *directory { "directory" } else { "file" }]);
    let display = fit_table(["name", "type"], rows, DISPLAY_BUDGET_BYTES)
        .into_iter()
        .map(Open::Known)
        .collect();
    Ok(PersistedToolResult {
        display,
        background: None,
        retained_output: None,
        title: crate::safe_title(format!("Read {target}")),
        output,
        metadata: serde_json::json!({
            "kind": "directory",
            "offset": window.offset,
            "limit": window.limit,
            "shown": shown,
            "total_entries": total,
            "next_offset": next_offset,
        }),
        attachments: Vec::new(),
        additional_messages: Vec::new(),
        loaded_tools: Vec::new(),
    })
}

#[cfg(test)]
mod tests;
