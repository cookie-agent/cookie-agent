//! Text the engine adds to a model's input from what the session log
//! records, rendered here so the clients show the user the same bytes the
//! model reads: the `AGENTS.md` turn, the memory snapshot turn, the frames
//! around a compaction or handoff summary, a deferred tools announcement, a changed
//! instructions announcement, the marker
//! after an interrupted reply, the marker that stands for an elided tool
//! output, the line a tool-emitted system message starts with, a loop
//! warning's start, and the label ahead of a user's file.

pub mod memory_snapshot;

use crate::{
    AgentMdEntry, AnnouncedPromptBlock, AnnouncedToolGroup, ArtifactRef, CheckpointReason,
    ContextCheckpointCommit, Open, ToolGroupSource, UnavailableToolGroup,
};

pub use memory_snapshot::{machine_memory_turn, snapshot_turn as memory_snapshot_turn};

/// Hex digits of the digest a user file's label shows.
const FILE_LABEL_DIGEST_CHARS: usize = 8;

/// Whether a request carries a user file's bytes after its label, and if
/// not, what the model can do instead: how [`user_file_label`] ends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileLabelEnding {
    /// The file follows the label in this request.
    IncludedBelow,
    /// Not in the request, but `read_artifact` returns it to this model.
    ReadArtifactReturnsIt,
    /// Not in the request, and only a machine can work on it: `transfer`
    /// copies it to one.
    UseTransfer,
    /// Not in the request, and the model has no tool that helps.
    OnlyName,
}

impl FileLabelEnding {
    /// The ending's text, the label's last part.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::IncludedBelow => "included below",
            Self::ReadArtifactReturnsIt => "not included; read_artifact returns it",
            Self::UseTransfer => "not included; use transfer to copy it to a machine you work on",
            Self::OnlyName => "not included; only its name is available",
        }
    }
}

/// The label a model or an ACP agent gets for a file the user attached
/// (`docs/site/specs/attachment-handling.md` section 4.1): its name, media
/// type, size, and the first hex digits of its digest, which name it for
/// `read_artifact`, `transfer`, and `<attach artifact=…/>`, then whether
/// this request carries it, as in
/// `[file Screenshot.jpg attached to this user message · image/jpeg · 671 KB · artifact 0c697e90 · included below]`.
#[must_use]
pub fn user_file_label(artifact: &ArtifactRef, ending: FileLabelEnding) -> String {
    format!("{} · {}]", user_file_label_head(artifact), ending.text())
}

/// A user file's label up to its ending, which names the file: what
/// [`user_file_label`] renders before ` · <ending>]`. The ending is the text
/// after the label's last ` · `.
#[must_use]
pub fn user_file_label_head(artifact: &ArtifactRef) -> String {
    let digest = &artifact.sha256[..artifact.sha256.len().min(FILE_LABEL_DIGEST_CHARS)];
    let mut label = String::from("[file");
    if let Some(name) = &artifact.filename {
        label.push(' ');
        label.push_str(name);
    }
    label.push_str(&format!(
        " attached to this user message · {} · {} · artifact {digest}",
        artifact.media_type,
        crate::human_bytes(artifact.byte_length)
    ));
    label
}

/// What opens the `AGENTS.md` turn, before the files.
pub const AGENT_MD_PREAMBLE: &str = "<system-reminder>\nAs you answer the user's questions, you can use the following context:\n# AGENTS.md\nCodebase and user instructions are shown below. Be sure to adhere to these instructions.\nIMPORTANT: These instructions OVERRIDE any default behavior and you MUST follow them exactly as written.";

/// What closes the `AGENTS.md` turn, after the files.
pub const AGENT_MD_FOOTNOTE: &str = "IMPORTANT: this context may or may not be relevant to your tasks. You should not respond to this context unless it is highly relevant to your task.";

/// One source of the `AGENTS.md` turn: the attachment that loaded its
/// files, whether they are a project's, and the files.
#[derive(Clone, Copy, Debug)]
pub struct AgentMdSource<'a> {
    pub attachment: &'a str,
    pub project: bool,
    pub user: bool,
    pub workspace: Option<&'a crate::AgentMdWorkspace>,
    pub entries: &'a [AgentMdEntry],
}

/// The `AGENTS.md` turn: daemon user, project, then workspace sources,
/// preserving attachment order. Legacy events retain their old rendering.
#[must_use]
pub fn agent_md_turn(loaded: &[AgentMdSource<'_>]) -> String {
    let several = loaded
        .iter()
        .filter(|source| !source.user && !source.project)
        .count()
        > 1;
    let files = loaded
        .iter()
        .filter(|source| source.user)
        .chain(loaded.iter().filter(|source| source.project))
        .chain(
            loaded
                .iter()
                .filter(|source| !source.user && !source.project),
        )
        .flat_map(|source| {
            source.entries.iter().map(move |entry| {
                let from = escape_attribute(entry.source.as_str());
                let runtime = if let Some(workspace) = source.workspace {
                    format!(
                        " runtime=\"{}\" machine=\"{}\" workspace=\"{}\"",
                        escape_attribute(source.attachment),
                        escape_attribute(&workspace.machine),
                        escape_attribute(&workspace.workspace),
                    )
                } else if several && !source.project && !source.user {
                    format!(" runtime=\"{}\"", escape_attribute(source.attachment))
                } else {
                    String::new()
                };
                format!(
                    "<contents from=\"{from}\"{runtime}>\n{}\n</contents>",
                    entry.content
                )
            })
        })
        .collect::<Vec<_>>();
    if files.is_empty() {
        return String::new();
    }
    let files = files.join("\n\n");
    format!("{AGENT_MD_PREAMBLE}\n\n{files}\n\n{AGENT_MD_FOOTNOTE}\n</system-reminder>")
}

/// A scoped instruction whose body is either here or already visible at
/// the indicated source in this very model context.
pub struct ScopedAgentMdView<'a> {
    pub delivery: &'a crate::ScopedAgentMdDelivery,
    pub already_visible: Option<&'a crate::ScopedAgentMdSource>,
}

/// A separate reminder after a native tool round, never part of tool output.
/// An unresolved reference does not render a reminder.
#[must_use]
pub fn scoped_agent_md_reminder(visible: &[ScopedAgentMdView<'_>]) -> Option<String> {
    let attrs = |source: &crate::ScopedAgentMdSource| {
        format!(
            "from=\"{}\" runtime=\"{}\" machine=\"{}\" workspace=\"{}\"",
            escape_attribute(source.path.as_str()),
            escape_attribute(source.attachment.as_str()),
            escape_attribute(&source.workspace.machine),
            escape_attribute(&source.workspace.workspace),
        )
    };
    let blocks = visible.iter().filter_map(|view| {
        let delivery = view.delivery;
        let scope = attrs(&delivery.source);
        let digest = &delivery.sha256;
        if let Some(already_visible) = view.already_visible {
            let previous = attrs(already_visible);
            Some(format!("<instructions {scope} sha256=\"{digest}\">\nUse the identical body already shown at <source {previous} sha256=\"{digest}\"/>.\n</instructions>"))
        } else {
            delivery.content.as_ref().map(|body| format!(
                "<contents {scope} sha256=\"{digest}\">\n{}\n</contents>",
                escape_xml_text(body)
            ))
        }
    }).collect::<Vec<_>>();
    (!blocks.is_empty()).then(|| format!(
        "<system-reminder>\n# Scoped AGENTS.md\nApply each file only within its directory tree on the identified machine and workspace. More specific instructions follow broader ones.\n\n{}\n</system-reminder>",
        blocks.join("\n\n")
    ))
}

/// `value` as an attribute of the elements the model reads: `&`, `"`,
/// `<`, and `>` escaped, nothing else.
#[must_use]
pub fn escape_xml_attribute(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// `value` as the text of an element the model reads: `&`, `<`, and `>`
/// escaped, so quotes and apostrophes read as written.
#[must_use]
pub fn escape_xml_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_attribute(value: &str) -> String {
    escape_xml_attribute(value)
}

/// What comes before a compaction summary in the turn the model reads.
pub const COMPACTION_SUMMARY_PREFIX: &str = "This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.\n\n<summary>\n";

/// What comes after a compaction summary in the turn the model reads.
pub const COMPACTION_SUMMARY_SUFFIX: &str = "\n</summary>\n\nPlease continue the conversation from where we left off without asking the user any further questions.";

/// The user turn a compaction summary reaches the model as.
#[must_use]
pub fn framed_compaction_summary(summary: &str) -> String {
    format!("{COMPACTION_SUMMARY_PREFIX}{summary}{COMPACTION_SUMMARY_SUFFIX}")
}

/// What comes before a summary another agent's turns hand over, in the turn
/// the model reads: the incoming agent's first prompt (an ACP agent's
/// `<session_summary>` block) or a native model's summary turn.
pub const SESSION_SUMMARY_PREFIX: &str = "<session_summary>\nThis session ran earlier with other agents. What follows is a summary of it up to now, written for you to continue from.\n\n";

/// What comes after a handed-over summary. Nothing follows it: the user's
/// message does.
pub const SESSION_SUMMARY_SUFFIX: &str = "\n</session_summary>";

/// The block a summary handed over to another agent reaches the model as.
#[must_use]
pub fn framed_session_summary(summary: &str) -> String {
    format!(
        "{SESSION_SUMMARY_PREFIX}{}{SESSION_SUMMARY_SUFFIX}",
        summary.trim()
    )
}

/// How a summary is introduced to the model, by why it was made.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SummaryFrame {
    /// The session was compacted, because its context grew too large or by
    /// hand: [`framed_compaction_summary`].
    Compaction,
    /// The session's agent changed and the summary hands it over, or a
    /// native model takes over an ACP agent's own summary:
    /// [`framed_session_summary`].
    Handoff,
}

impl SummaryFrame {
    /// The frame of a checkpoint made for `reason`: an `agent_switch`
    /// checkpoint hands the session over; every other one compacts it.
    #[must_use]
    pub fn of_reason(reason: Option<&Open<CheckpointReason>>) -> Self {
        match reason.and_then(Open::known) {
            Some(CheckpointReason::AgentSwitch { .. }) => Self::Handoff,
            _ => Self::Compaction,
        }
    }

    /// The frame of `commit`'s summary.
    #[must_use]
    pub fn of_checkpoint(commit: &ContextCheckpointCommit) -> Self {
        Self::of_reason(commit.reason.as_ref())
    }

    /// `summary` in this frame, as the model reads it.
    #[must_use]
    pub fn frame(self, summary: &str) -> String {
        match self {
            Self::Compaction => framed_compaction_summary(summary),
            Self::Handoff => framed_session_summary(summary),
        }
    }

    /// The frame `text` is a summary in, if it is one.
    #[must_use]
    pub fn framing(text: &str) -> Option<Self> {
        if text.starts_with(COMPACTION_SUMMARY_PREFIX) && text.ends_with(COMPACTION_SUMMARY_SUFFIX)
        {
            Some(Self::Compaction)
        } else if text.starts_with(SESSION_SUMMARY_PREFIX) && text.ends_with(SESSION_SUMMARY_SUFFIX)
        {
            Some(Self::Handoff)
        } else {
            None
        }
    }
}

/// The user turn that follows a reply an interrupt cut off, from the next
/// request on, when the reply kept any content.
///
/// The engine adds it when it assembles a request, never to the log: the
/// log records what the model actually produced, and the marker tells the
/// model that the fragment it sees is neither its ending nor a user's
/// message. The wording names no cause: the user, a delegating parent, or
/// shutdown may have cancelled the run.
pub const INTERRUPTED_TURN_MARKER: &str =
    "[Response interrupted — it was cut off before it finished]";

/// Starts the line a tool-emitted system message's user turn opens with.
pub const TOOL_EMITTED_SYSTEM_USER_MARKER: &str =
    "[tool-emitted system message; materialized as user history]";

/// Starts every loop warning the engine appends to a tool's output.
pub const LOOP_WARNING_MARKER: &str = "\n\n<system-reminder>\nRepeated tool calls detected";

/// The loop warning at the end of a tool's `output`, if it carries one,
/// without the blank line that separates it: what the model read beyond
/// the tool's own output.
#[must_use]
pub fn loop_warning(output: &str) -> Option<&str> {
    output
        .rfind(LOOP_WARNING_MARKER)
        .map(|index| &output[index + 2..])
}

/// `output` without the loop warning at its end, if it carries one.
#[must_use]
pub fn without_loop_warning(output: &str) -> &str {
    output
        .rfind(LOOP_WARNING_MARKER)
        .map_or(output, |index| &output[..index])
}

/// What the model reads in place of a tool output that left its context
/// for an artifact: the artifact's ID (the hex SHA-256 of
/// `artifact://sha256/<hex>`), the output's size, and how many messages
/// the tool emitted with it, which go with it.
#[must_use]
pub fn tool_output_elision_marker(
    artifact_id: &str,
    original_bytes: u64,
    additional_message_count: usize,
) -> String {
    let mut marker = format!(
        "[tool output elided; {original_bytes} bytes retained; read it with `read_artifact(artifact=\"{artifact_id}\")`]"
    );
    if additional_message_count > 0 {
        marker.push_str(&format!(
            " {additional_message_count} tool-emitted message(s) were elided with this result and are not recoverable."
        ));
    }
    marker
}

/// The user turn a changed instructions announcement renders as in the
/// model's history (stable prefix spec, section 6.3). A block's text is the
/// system prompt's own, so it is not escaped.
/// One of the engine's own notices to the model, such as changed
/// instructions or a goal the user paused, as the model reads it: inside
/// `<system-reminder>` tags. What other agents and jobs send keeps its own
/// element (`<subagent_report>`, `<agent_message>`, ...).
#[must_use]
pub fn system_reminder(body: &str) -> String {
    format!("<system-reminder>\n{}\n</system-reminder>", body.trim_end())
}

/// What opens the notice of a reply's tags that attached nothing: each
/// follows on a line of its own, `- <what it named>: <why>`.
pub const ATTACHMENT_FAILURES_LEAD: &str = "Attachments of your last reply that were not attached:";

/// The notice of a reply's tags that attached nothing, one line of
/// `notes` each.
#[must_use]
pub fn attachment_failures(notes: &[String]) -> String {
    let mut text = String::from(ATTACHMENT_FAILURES_LEAD);
    for note in notes {
        text.push_str("\n- ");
        text.push_str(note);
    }
    system_reminder(&text)
}

/// The lines of an [`attachment_failures`] notice, each `- …`, or of one
/// that earlier builds wrote (lines of `[attachment not attached] …`
/// after [`TOOL_EMITTED_SYSTEM_USER_MARKER`]); `None` for any other text.
#[must_use]
pub fn attachment_failure_lines(text: &str) -> Option<&str> {
    if let Some(notes) = text
        .strip_prefix("<system-reminder>\n")
        .and_then(|rest| rest.strip_prefix(ATTACHMENT_FAILURES_LEAD))
        .and_then(|rest| rest.strip_prefix('\n'))
        .and_then(|rest| rest.strip_suffix("\n</system-reminder>"))
    {
        return Some(notes);
    }
    let notes = text
        .strip_prefix(TOOL_EMITTED_SYSTEM_USER_MARKER)?
        .trim_start_matches('\n');
    notes
        .starts_with("[attachment not attached]")
        .then_some(notes)
}

#[must_use]
pub fn prompt_blocks_announcement(blocks: &[AnnouncedPromptBlock]) -> String {
    let mut text = String::from("<instructions_changed>\n");
    for block in blocks {
        let name = escape_attribute(&block.key);
        match &block.text {
            Some(body) => {
                text.push_str(&format!("<block name=\"{name}\">\n"));
                text.push_str(body.trim_end());
                text.push_str("\n</block>\n");
            }
            None => text.push_str(&format!("<block name=\"{name}\" removed=\"true\"/>\n")),
        }
    }
    text.push_str(
        "</instructions_changed>\nEach block replaces the part of the system prompt it names, and a removed block no longer applies: runtimes is where this session's tools work, attachments how to attach files to a reply, no_reply how to end a turn with nothing for the user, tool_instructions the <tool_instructions> sections, and skills the skill listing.",
    );
    system_reminder(&text)
}

/// What opens the first announcement of deferred tools that became loadable
/// since the latest checkpoint.
pub const DEFERRED_TOOLS_ADDED: &str = "The following deferred tool groups are now available via `tool_search`. Their schemas are NOT loaded — calling them directly will fail. Use `tool_search` with query \"select:<name>[,<name>...]\" to load tool schemas before calling them, or with keywords to load the best matches (\"+word\" requires a word in the tool's name):";

/// What opens a later announcement of deferred tools that became loadable;
/// the first one explained tool_search.
pub const DEFERRED_TOOLS_ADDED_MORE: &str =
    "More deferred tool groups are now available via `tool_search`:";

/// [`DEFERRED_TOOLS_ADDED`] where nothing loads a tool: `tool_search` reads
/// definitions and `tool_call` runs them (tools on demand).
pub const DEFERRED_TOOLS_ADDED_CALL: &str = "The following deferred tool groups are available through `tool_search` and `tool_call`. They are not in your tool list: call `tool_search` with query \"select:<name>[,<name>...]\", or with keywords (\"+word\" requires a word in the tool's name), to read a tool's definition, then run it with `tool_call` (its name and arguments):";

/// What opens a later announcement of [`DEFERRED_TOOLS_ADDED_CALL`]'s.
pub const DEFERRED_TOOLS_ADDED_MORE_CALL: &str =
    "More deferred tool groups are now available through `tool_search` and `tool_call`:";

/// What opens an announcement of deferred tools that left.
pub const DEFERRED_TOOLS_REMOVED: &str = "The following deferred tool groups are no longer available in this session. Do not search for them — `tool_search` will return no match:";

/// The user turn a deferred tools announcement renders as in the model's
/// history (deferred tools spec section 7.2): the groups that became
/// loadable, each with its summary the first time, then those that left.
/// `first` is whether no earlier announcement since the latest checkpoint
/// added groups; only the first explains tool_search. With `via_tool_call`
/// nothing loads the tools: the wording points at `tool_call`.
#[must_use]
pub fn deferred_tools_announcement(
    added: &[AnnouncedToolGroup],
    removed: &[AnnouncedToolGroup],
    first: bool,
    via_tool_call: bool,
) -> String {
    fn group(text: &mut String, group: &AnnouncedToolGroup) {
        text.push_str(&format!(
            "<group name=\"{}\" source=\"{}\"",
            escape_attribute(&group.name),
            source_label(group.source)
        ));
        if let Some(summary) = &group.summary {
            text.push_str(&format!(" summary=\"{}\"", escape_attribute(summary)));
        }
        text.push_str(">\n");
        for tool in &group.tools {
            text.push_str(tool);
            text.push('\n');
        }
        text.push_str("</group>");
    }
    let mut parts = Vec::new();
    if !added.is_empty() {
        let header = match (first, via_tool_call) {
            (true, false) => DEFERRED_TOOLS_ADDED,
            (false, false) => DEFERRED_TOOLS_ADDED_MORE,
            (true, true) => DEFERRED_TOOLS_ADDED_CALL,
            (false, true) => DEFERRED_TOOLS_ADDED_MORE_CALL,
        };
        let mut text = format!("{header}\n");
        for (index, announced) in added.iter().enumerate() {
            if index > 0 {
                text.push('\n');
            }
            group(&mut text, announced);
        }
        parts.push(text);
    }
    if !removed.is_empty() {
        let mut text = format!("{DEFERRED_TOOLS_REMOVED}\n");
        for (index, announced) in removed.iter().enumerate() {
            if index > 0 {
                text.push('\n');
            }
            group(&mut text, announced);
        }
        parts.push(text);
    }
    system_reminder(&parts.join("\n\n"))
}

/// The user turn a `tools_availability_announced` event renders as (session
/// tool groups spec, section 8.2): tools the round declared that left, on
/// one machine (with where they still are) or everywhere, then those that
/// came back.
#[must_use]
pub fn tools_availability_notice(
    unavailable: &[UnavailableToolGroup],
    available_again: &[UnavailableToolGroup],
) -> String {
    fn group(text: &mut String, group: &UnavailableToolGroup) {
        text.push_str(&format!(
            "<group name=\"{}\" source=\"{}\"",
            escape_attribute(&group.name),
            source_label(group.source)
        ));
        if !group.available_on.is_empty() {
            text.push_str(&format!(
                " available_on=\"{}\"",
                escape_attribute(&group.available_on.join(", "))
            ));
        }
        text.push_str(">\n");
        for tool in &group.tools {
            text.push_str(tool);
            text.push('\n');
        }
        text.push_str("</group>");
    }
    /// The parts of `groups`, one per machine (every machine first), each
    /// opened by `header(machine)`.
    fn parts(
        groups: &[UnavailableToolGroup],
        header: impl Fn(Option<&str>) -> String,
    ) -> Vec<String> {
        let mut machines = Vec::<Option<&str>>::new();
        for group in groups {
            let machine = group.machine.as_deref();
            if !machines.contains(&machine) {
                machines.push(machine);
            }
        }
        machines.sort();
        machines
            .into_iter()
            .map(|machine| {
                let mut text = format!("{}\n", header(machine));
                for (index, member) in groups
                    .iter()
                    .filter(|group| group.machine.as_deref() == machine)
                    .enumerate()
                {
                    if index > 0 {
                        text.push('\n');
                    }
                    group(&mut text, member);
                }
                text
            })
            .collect()
    }
    let mut text = parts(unavailable, |machine| {
        match machine {
        Some(machine) => format!(
            "The following tool groups are no longer available on the machine \"{machine}\" in this session. Calls to them with machine=\"{machine}\" will fail; they are still available on the machines each group lists:"
        ),
        None => "The following tool groups are no longer available in this session. Their tools stay listed until the context is next refreshed, but calls to them will fail:".to_owned(),
    }
    });
    text.extend(parts(available_again, |machine| match machine {
        Some(machine) => format!(
            "The following tool groups are available again on the machine \"{machine}\" in this session:"
        ),
        None => "The following tool groups are available again in this session:".to_owned(),
    }));
    system_reminder(&text.join("\n\n"))
}

fn source_label(source: ToolGroupSource) -> &'static str {
    match source {
        ToolGroupSource::Mcp => "mcp",
        ToolGroupSource::Plugin => "plugin",
        ToolGroupSource::Builtin => "builtin",
        ToolGroupSource::Unknown => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        FileLabelEnding, LOOP_WARNING_MARKER, loop_warning, user_file_label, user_file_label_head,
        without_loop_warning,
    };

    #[test]
    fn a_file_label_names_the_artifact_by_its_first_digits() {
        let artifact = |filename: Option<&str>| crate::ArtifactRef {
            sha256: format!("5f2c81d0{}", "a".repeat(56)),
            byte_length: 3_355_443,
            media_type: crate::FILE_UPLOAD_MEDIA_TYPE.into(),
            filename: filename.map(str::to_owned),
            folder: None,
        };
        assert_eq!(
            user_file_label_head(&artifact(Some("report.zip"))),
            "[file report.zip attached to this user message · application/octet-stream · 3.2 MB \
             · artifact 5f2c81d0"
        );
        assert_eq!(
            user_file_label_head(&artifact(None)),
            "[file attached to this user message · application/octet-stream · 3.2 MB · artifact \
             5f2c81d0"
        );
        // The ending is the text after the last ` · `, whatever the name.
        let named = artifact(Some("a · b.zip"));
        for ending in [
            FileLabelEnding::IncludedBelow,
            FileLabelEnding::ReadArtifactReturnsIt,
            FileLabelEnding::UseTransfer,
            FileLabelEnding::OnlyName,
        ] {
            let label = user_file_label(&named, ending);
            let (head, tail) = label.rsplit_once(" · ").unwrap();
            assert_eq!(head, user_file_label_head(&named));
            assert_eq!(tail, format!("{}]", ending.text()));
        }
    }

    #[test]
    fn a_loop_warning_splits_from_the_output_it_ends() {
        let output = format!("listing{LOOP_WARNING_MARKER}: you have made ...\n</system-reminder>");
        assert_eq!(without_loop_warning(&output), "listing");
        assert_eq!(
            loop_warning(&output),
            Some(
                "<system-reminder>\nRepeated tool calls detected: you have made ...\n</system-reminder>"
            )
        );
        assert_eq!(loop_warning("listing"), None);
        assert_eq!(without_loop_warning("listing"), "listing");
    }
}
