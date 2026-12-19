//! What the engine adds to a model's input beyond the conversation, as the
//! transcript shows it, so nothing reaches the model unseen: the memory
//! snapshot turn, a changed instructions announcement, and the context a
//! subagent inherits from its parent, each a row whose body is the text the
//! model reads; and the notes a tool row gets for what its result sent
//! beyond the tool's own output (a loop warning, tool-emitted messages, an
//! elision marker). What an ACP agent's session is given shows as its
//! system prompt ([`crate::rows::system_prompt_summary`]).

use cookie_agent_protocol::{
    AnnouncedPromptBlock, DelegatedContextRole, DelegatedContextTurn, DisplayBlock, Open,
    ToolEmittedContent, ToolEmittedMessage, ToolEmittedMessageRole, model_text,
};

/// Which added input a [`crate::TranscriptItem::ModelInput`] row is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ModelInputKind {
    /// A directory-scoped AGENTS.md body or digest reference from a tool round.
    ScopedAgentMd,
    /// The memory snapshot turn, shown when it differs from the last one.
    Memory,
    /// Instructions that changed since the system prompt carried them.
    PromptBlocks,
    /// The parent's conversation a subagent starts from.
    InheritedContext,
    /// The context before the conversation composed again between
    /// compactions (frozen context spec, section 7.2).
    Refresh,
    /// Earlier reasoning the model is no longer sent (frozen context spec,
    /// section 7.1).
    ReasoningCut,
    /// Tools declared up front that left mid-round, or came back (session
    /// tool groups spec, section 8.2).
    ToolsAvailability,
}

impl ModelInputKind {
    /// A stable label for keys and test IDs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ScopedAgentMd => "scoped-agent-md",
            Self::Memory => "memory",
            Self::PromptBlocks => "prompt-blocks",
            Self::InheritedContext => "inherited-context",
            Self::Refresh => "refresh",
            Self::ReasoningCut => "reasoning-cut",
            Self::ToolsAvailability => "tools-availability",
        }
    }
}

/// The memory row's heading: `memory · 42 lines`, or that the model has
/// none from here on.
pub fn memory_header(text: &str) -> String {
    if text.is_empty() {
        "memory · none in the model's context from here on".to_owned()
    } else {
        format!("memory · {}", lines(text))
    }
}

/// A changed instructions row's heading and body: the blocks that changed,
/// then the turn the model reads.
/// The tools availability row's heading and text: `tools no longer
/// available · coding on labpc, exa`, and the notice as the model reads it.
pub fn tools_availability(
    unavailable: &[cookie_agent_protocol::UnavailableToolGroup],
    available_again: &[cookie_agent_protocol::UnavailableToolGroup],
) -> (String, String) {
    let name = |group: &cookie_agent_protocol::UnavailableToolGroup| match &group.machine {
        Some(machine) => format!("{} on {machine}", group.name),
        None => group.name.clone(),
    };
    let mut parts = Vec::new();
    if !unavailable.is_empty() {
        parts.push(format!(
            "tools no longer available · {}",
            unavailable.iter().map(name).collect::<Vec<_>>().join(", ")
        ));
    }
    if !available_again.is_empty() {
        parts.push(format!(
            "tools available again · {}",
            available_again
                .iter()
                .map(name)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    (
        parts.join("; "),
        model_text::tools_availability_notice(unavailable, available_again),
    )
}

pub fn prompt_blocks(blocks: &[AnnouncedPromptBlock]) -> (String, String) {
    let keys = blocks
        .iter()
        .map(|block| match block.text {
            Some(_) => block.key.clone(),
            None => format!("{} removed", block.key),
        })
        .collect::<Vec<_>>();
    (
        format!("instructions changed · {}", keys.join(", ")),
        model_text::prompt_blocks_announcement(blocks),
    )
}

/// The inherited context row's heading and body: each turn under the
/// role it has in the model's history.
pub fn inherited_context(turns: &[DelegatedContextTurn]) -> (String, String) {
    let body = turns
        .iter()
        .map(|turn| {
            let role = match turn.role {
                DelegatedContextRole::User => "user",
                DelegatedContextRole::Assistant => "assistant",
            };
            format!("── {role}\n{}", turn.text)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let count = if turns.len() == 1 {
        "1 turn".to_owned()
    } else {
        format!("{} turns", turns.len())
    };
    (format!("context from the parent · {count}"), body)
}

/// The inherited context row's heading for the agent's own subagent: what
/// its agent hands it of the context cookie gave the parent, its parent's
/// system prompt (Codex passes it to the threads it spawns).
pub fn inherited_system_prompt_header(text: &str) -> String {
    format!(
        "context from the parent · its system prompt · {}",
        lines(text)
    )
}

/// Every file of the `AGENTS.md` turn `sources` make, in the turn's order
/// (user, project, then workspaces), and the turn as the model reads it.
pub fn agent_md_turn(
    sources: &[crate::AgentMdSourceState],
) -> (Vec<cookie_agent_protocol::AgentMdEntry>, String) {
    let entries = sources
        .iter()
        .filter(|source| source.user)
        .chain(sources.iter().filter(|source| source.project))
        .chain(
            sources
                .iter()
                .filter(|source| !source.user && !source.project),
        )
        .flat_map(|source| source.entries.iter().cloned())
        .collect();
    let sources = sources
        .iter()
        .map(|source| model_text::AgentMdSource {
            attachment: &source.attachment,
            project: source.project,
            user: source.user,
            workspace: source.workspace.as_ref(),
            entries: &source.entries,
        })
        .collect::<Vec<_>>();
    (entries, model_text::agent_md_turn(&sources))
}

/// The refresh row: its heading, with the reason, and its body, the parts
/// composed again and what that costs (frozen context spec, section 7.2).
pub fn refresh_row(
    reason: cookie_agent_protocol::RefreshReason,
    changed: &cookie_agent_protocol::RefreshedParts,
) -> (String, String) {
    use cookie_agent_protocol::RefreshReason;
    let reason = match reason {
        RefreshReason::EngineUpdated => "cookie was updated",
        RefreshReason::ToolsChanged => "tools changed",
        RefreshReason::AgentChanged => "the agent changed",
        RefreshReason::Unknown => "the context changed",
    };
    let mut parts = Vec::new();
    if changed.system_prompt {
        parts.push("system prompt".to_owned());
    }
    let tools = &changed.tools;
    let tool_count = tools.added.len() + tools.removed.len() + tools.changed.len();
    if tool_count > 0 {
        parts.push(format!(
            "tools ({tool_count} {})",
            if tool_count == 1 { "change" } else { "changes" }
        ));
    }
    if changed.agent_md {
        parts.push("AGENTS.md".to_owned());
    }
    if changed.memory {
        parts.push("memory".to_owned());
    }
    let header = if parts.is_empty() {
        format!("context refreshed · {reason}")
    } else {
        format!("context refreshed · {reason} · {}", parts.join(" · "))
    };
    let mut body = Vec::new();
    for (label, names) in [
        ("added", &tools.added),
        ("removed", &tools.removed),
        ("changed", &tools.changed),
    ] {
        if !names.is_empty() {
            body.push(format!("tools {label}: {}", names.join(", ")));
        }
    }
    body.push(
        "The context before the conversation was composed again: the prompt cache is written \
         again from the start, and earlier thinking is no longer sent."
            .to_owned(),
    );
    (header, body.join("\n"))
}

/// The row of a `native_replay_cut` the clients show, its heading and its
/// body: earlier reasoning is no longer sent. A cut after a compaction or a
/// refresh shows no row of its own, since that row stands for it (frozen
/// context spec, section 7.1). A provider's drop says the reason it gave,
/// in the heading as the provider wrote it and in the body in words.
pub fn reasoning_cut_row(
    cause: cookie_agent_protocol::ReplayCutCause,
    dropped: &[cookie_agent_protocol::DroppedReasoning],
) -> Option<(String, String)> {
    use cookie_agent_protocol::ReplayCutCause;
    const HEADER: &str = "earlier thinking no longer sent";
    let why = match cause {
        ReplayCutCause::Compaction | ReplayCutCause::Refreshed => return None,
        ReplayCutCause::Refused => {
            "The provider refused the earlier thinking, because the conversation before it changed \
             since it was made; the request was sent again without it."
        }
        ReplayCutCause::PrefixChanged | ReplayCutCause::Unknown => {
            "The conversation before the earlier thinking changed since it was made, so the \
             provider would refuse it."
        }
        ReplayCutCause::ProviderDropped => return Some(provider_dropped_row(HEADER, dropped)),
        ReplayCutCause::MediaTrimmed => {
            return Some((
                format!("{HEADER} · older images were removed to fit the request"),
                "Older images were removed from the request to keep it within the model's image \
                 limits, which changed the conversation before the earlier thinking."
                    .to_owned(),
            ));
        }
    };
    Some((HEADER.to_owned(), why.to_owned()))
}

/// The row of a provider's drop: the reasons it gave, each once.
fn provider_dropped_row(
    header: &str,
    dropped: &[cookie_agent_protocol::DroppedReasoning],
) -> (String, String) {
    let mut reasons = Vec::<&str>::new();
    for block in dropped {
        if !reasons.contains(&block.reason.as_str()) {
            reasons.push(&block.reason);
        }
    }
    if reasons.is_empty() {
        return (
            header.to_owned(),
            "The provider left the earlier thinking out of a request, so later requests do not \
             send it."
                .to_owned(),
        );
    }
    let words = reasons
        .iter()
        .filter_map(|reason| match *reason {
            "prefix_binding_mismatch" => {
                Some("the conversation before it changed since it was made")
            }
            "model_binding_mismatch" => Some("another model made it"),
            _ => None,
        })
        .collect::<Vec<_>>();
    let mut body = String::from("The provider left the earlier thinking out of a request");
    if !words.is_empty() {
        body.push_str(", because ");
        body.push_str(&words.join(", and "));
    }
    body.push_str(", so later requests do not send it.\nThe provider's reason: ");
    body.push_str(&reasons.join(", "));
    (
        format!("{header} · the provider dropped it: {}", reasons.join(", ")),
        body,
    )
}

/// The note in a reply an interrupt cut off: the marker the model reads
/// after it from the next request on, when the reply kept content, else
/// only that it was interrupted.
pub fn interrupted_note(marked: bool) -> String {
    if marked {
        format!(
            "model interrupted · later requests follow this reply with: {}",
            model_text::INTERRUPTED_TURN_MARKER
        )
    } else {
        "model interrupted".to_owned()
    }
}

fn lines(text: &str) -> String {
    match crate::rows::display_line_count(text) {
        1 => "1 line".to_owned(),
        count => format!("{count} lines"),
    }
}

/// The note a tool row shows for the loop warning its output carries.
pub fn loop_warning_note(output: &str) -> Option<Open<DisplayBlock>> {
    model_text::loop_warning(output)
        .map(|warning| note(format!("Sent to the model with this result:\n{warning}")))
}

/// The notes a tool row shows for the messages its result emitted, each a
/// user turn after the tool's result in the model's history.
pub fn emitted_message_notes(messages: &[ToolEmittedMessage]) -> Vec<Open<DisplayBlock>> {
    messages
        .iter()
        .map(|message| {
            let mut text =
                String::from("Sent to the model after this result, as a user message:\n");
            if message.role == ToolEmittedMessageRole::System {
                text.push_str(model_text::TOOL_EMITTED_SYSTEM_USER_MARKER);
                text.push('\n');
            }
            let parts = message
                .content
                .iter()
                .map(|part| match part {
                    ToolEmittedContent::Text(text) => text.clone(),
                    ToolEmittedContent::File(file) => format!(
                        "[file: {} ({})]",
                        file.filename.as_deref().unwrap_or("unnamed"),
                        file.mime_type.as_str()
                    ),
                })
                .collect::<Vec<_>>();
            text.push_str(&parts.join("\n"));
            note(text)
        })
        .collect()
}

/// The note a tool row shows once its output left the model's context:
/// the marker the model reads in its place.
pub fn elision_note(
    retained_uri: &str,
    original_bytes: u64,
    emitted_messages: usize,
) -> Open<DisplayBlock> {
    let artifact = retained_uri
        .strip_prefix("artifact://sha256/")
        .unwrap_or(retained_uri);
    note(format!(
        "Left the model's context; the model reads instead:\n{}",
        model_text::tool_output_elision_marker(artifact, original_bytes, emitted_messages)
    ))
}

fn note(text: String) -> Open<DisplayBlock> {
    Open::Known(DisplayBlock::Text {
        text,
        omitted_lines: None,
    })
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{
        DelegatedContextRole, DelegatedContextTurn, DisplayBlock, Open, ToolEmittedContent,
        ToolEmittedMessage, ToolEmittedMessageRole, model_text::LOOP_WARNING_MARKER,
    };

    use super::{
        elision_note, emitted_message_notes, inherited_context, loop_warning_note, memory_header,
    };

    fn text(block: &Open<DisplayBlock>) -> &str {
        match block {
            Open::Known(DisplayBlock::Text { text, .. }) => text,
            other => panic!("not a text block: {other:?}"),
        }
    }

    #[test]
    fn a_tool_rows_notes_quote_what_the_model_reads() {
        let output = format!("ls{LOOP_WARNING_MARKER}: you have made …\n</system-reminder>");
        let warning = loop_warning_note(&output).expect("a warning");
        assert!(text(&warning).ends_with(
            "<system-reminder>\nRepeated tool calls detected: you have made …\n</system-reminder>"
        ));
        assert!(loop_warning_note("ls").is_none());

        let system = ToolEmittedMessage {
            role: ToolEmittedMessageRole::System,
            content: vec![ToolEmittedContent::Text("Mind the cwd.".into())],
        };
        let notes = emitted_message_notes(&[system]);
        assert_eq!(
            text(&notes[0]),
            "Sent to the model after this result, as a user message:\n\
             [tool-emitted system message; materialized as user history]\nMind the cwd."
        );

        let elided = elision_note("artifact://sha256/abc", 12, 1);
        assert_eq!(
            text(&elided),
            "Left the model's context; the model reads instead:\n[tool output elided; 12 bytes \
             retained; read it with `read_artifact(artifact=\"abc\")`] 1 tool-emitted message(s) \
             were elided with this result and are not recoverable."
        );
    }

    #[test]
    fn inherited_context_lists_each_turn_under_its_role() {
        let turns = [
            DelegatedContextTurn {
                role: DelegatedContextRole::User,
                text: "Fix the build.".into(),
            },
            DelegatedContextTurn {
                role: DelegatedContextRole::Assistant,
                text: "On it.".into(),
            },
        ];
        let (header, body) = inherited_context(&turns);
        assert_eq!(header, "context from the parent · 2 turns");
        assert_eq!(body, "── user\nFix the build.\n── assistant\nOn it.");
        assert_eq!(
            memory_header(""),
            "memory · none in the model's context from here on"
        );
        assert_eq!(memory_header("a\nb"), "memory · 2 lines");
    }
}
