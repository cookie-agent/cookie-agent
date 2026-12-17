//! How the transcript's non-message rows read in every client: producer
//! messages (goal control, background-call reports, delegation reports),
//! goals, and the system prompt and tools rows pinned at its top, with the
//! bounds every client shows an opened row's body within.

use cookie_agent_protocol::{
    AgentId, AgentSnapshot, GoalStatus, ProducerDeliveryMode, ProducerOwner, SessionMeta,
};

use crate::SessionState;

/// The most lines an opened row shows of its body (the tools row's list
/// included).
pub const MAX_EXPANDED_BODY_LINES: usize = 64;

/// The most bytes an opened row shows of its body.
pub const MAX_EXPANDED_BODY_BYTES: usize = 8 * 1024;

/// The most lines the opened system prompt row shows.
pub const MAX_SYSTEM_PROMPT_BODY_LINES: usize = 256;

/// The most bytes the opened system prompt row shows.
pub const MAX_SYSTEM_PROMPT_BODY_BYTES: usize = 32 * 1024;

/// The one-line summary of a producer message: its description when it has
/// one, else who produced it and how it is delivered.
pub fn producer_summary(
    owner: &ProducerOwner,
    mode: ProducerDeliveryMode,
    description: Option<&str>,
) -> String {
    if let Some(description) = description.filter(|text| !text.trim().is_empty()) {
        return description.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    format!(
        "{} · {}",
        producer_owner_label(owner),
        producer_mode_label(mode)
    )
}

/// A message the session's parent sent it, which clients show as a user
/// message bubble labelled with where it came from: a `send_message`
/// call's, the task an ACP agent's subagent started with, or a message the
/// ACP agent's subagent got from its parent. Every other agent's message
/// shows as a [`MessageBlock`], as do subagent reports.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MessageBubble {
    /// The sending session, when the client knows it: the label opens it.
    pub sender: Option<cookie_agent_protocol::SessionId>,
    /// Where it came from: `from parent agent explore_1a2b3c4d`, `from
    /// sibling agent …`, `from agent …` (elsewhere in the tree), or `from
    /// another session <uuid>`.
    pub label: String,
}

/// The `from …` label of a description that starts with
/// [`cookie_agent_protocol::AGENT_MESSAGE_DESCRIPTION_PREFIX`].
fn source_label(description: &str) -> Option<String> {
    let source = description
        .strip_prefix(cookie_agent_protocol::AGENT_MESSAGE_DESCRIPTION_PREFIX)?
        .trim();
    (!source.is_empty()).then(|| format!("from {source}"))
}

/// The [`MessageBubble`] a producer message of `owner` is, in a session
/// whose parent is `parent`: one its parent sent. `None` for any other
/// producer message: another agent's shows as a [`MessageBlock`]
/// ([`received_message`]), anything else as a row of its own.
#[must_use]
pub fn producer_bubble(
    owner: &ProducerOwner,
    description: Option<&str>,
    parent: Option<cookie_agent_protocol::SessionId>,
) -> Option<MessageBubble> {
    // A subagent's report is a block, whichever kind of agent it reports to.
    if owner.subagent_report_child().is_some() {
        return None;
    }
    match owner {
        ProducerOwner::Agent { session_id } => {
            if parent != Some(*session_id) {
                return None;
            }
            let label = description
                .and_then(source_label)
                // Before the label named the sender: its agent type.
                .unwrap_or_else(|| "from parent agent".to_owned());
            Some(MessageBubble {
                sender: Some(*session_id),
                label,
            })
        }
        ProducerOwner::AcpAgent { .. } => {
            // The message of a session that has no parent to have sent it
            // is a block, as in a turn.
            parent?;
            let label = description.and_then(source_label).or_else(|| {
                (description == Some(cookie_agent_protocol::LEGACY_ACP_TASK_DESCRIPTION))
                    .then(|| "from parent agent".to_owned())
            })?;
            Some(MessageBubble {
                sender: parent,
                label,
            })
        }
        _ => None,
    }
}

/// The [`MessageBubble`] a delegated session's input `text` is when it is
/// the task an agent gave it: an `<agent_message>` from its parent `parent`
/// that came with the delegation (`origin`), as every later message from the
/// parent does. `None` for any other input: the user's, a cron job's task,
/// or a task from before tasks came as messages.
#[must_use]
pub fn delegated_task_bubble(
    origin: Option<&cookie_agent_protocol::EventOrigin>,
    text: &str,
    parent: Option<cookie_agent_protocol::SessionId>,
) -> Option<MessageBubble> {
    let parent = parent?;
    if origin?.as_str() != cookie_agent_protocol::DELEGATION_ORIGIN {
        return None;
    }
    let sender = agent_message_sender(text)?;
    Some(MessageBubble {
        sender: Some(parent),
        label: format!(
            "from {}",
            cookie_agent_protocol::message_source(
                cookie_agent_protocol::MessageSource::Parent,
                Some(sender),
                parent,
            )
        ),
    })
}

/// Who an `<agent_message>` names as its sender; `None` for any other text.
fn agent_message_sender(text: &str) -> Option<&str> {
    let text = text.trim();
    let (sender, rest) = text
        .strip_prefix("<agent_message from=\"")?
        .split_once('"')?;
    (rest.starts_with(">\n") && text.ends_with("</agent_message>")).then_some(sender)
}

/// A message between agents that shows as a block of its own, out of any
/// worked-for fold: one the session sent with `send_message`, or one
/// another agent but its parent sent it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MessageBlock {
    /// Whether the session sent it.
    pub sent: bool,
    /// The other session, when the client knows it.
    pub peer: Option<cookie_agent_protocol::SessionId>,
    /// The handle a sent message names its recipient by
    /// (`explore_1a2b3c4d`), when it does not name it by ID: the client
    /// finds the session in the tree it knows.
    pub handle: Option<String>,
    /// Who it went to or came from: `to explore_1a2b3c4d`, `from subagent
    /// …`, `from sibling agent …`.
    pub label: String,
    /// The message.
    pub text: String,
}

impl MessageBlock {
    /// Its title: `Message to explore_1a2b3c4d`.
    #[must_use]
    pub fn title(&self) -> String {
        format!("Message {}", self.label)
    }

    /// Its first line with text.
    #[must_use]
    pub fn preview(&self) -> &str {
        self.text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
    }

    /// Its header: its [`Self::title`], then its [`Self::preview`].
    #[must_use]
    pub fn header(&self) -> String {
        let preview = self.preview();
        if preview.is_empty() {
            format!("Message {}", self.label)
        } else {
            format!("Message {}: {preview}", self.label)
        }
    }
}

/// The [`MessageBlock`] a producer message of `owner` is, in a session
/// whose parent is `parent`: another agent's message, not its parent's
/// (that one is a [`MessageBubble`]), or a subagent's report.
#[must_use]
pub fn received_message(
    owner: &ProducerOwner,
    description: Option<&str>,
    parent: Option<cookie_agent_protocol::SessionId>,
    body: &str,
) -> Option<MessageBlock> {
    // A subagent's report: of a turn it finished (native), a message to an
    // idle ACP session from one of the agent's own subagents, or of a
    // delegation in the background that ended.
    if let Some(child) = owner.subagent_report_child() {
        return Some(subagent_report(Some(child), description, body));
    }
    let session_id = match owner {
        ProducerOwner::Agent { session_id } => session_id,
        ProducerOwner::Delegation { .. } => return Some(subagent_report(None, description, body)),
        // An idle ACP session's message from a session it cannot name, when
        // it has no parent to have sent it. The parent's is a bubble.
        ProducerOwner::AcpAgent { .. } => {
            if parent.is_some() {
                return None;
            }
            let label = description.and_then(source_label)?;
            return Some(MessageBlock {
                sent: false,
                peer: None,
                handle: None,
                label,
                text: agent_message_body(body).to_owned(),
            });
        }
        _ => return None,
    };
    if parent == Some(*session_id) {
        return None;
    }
    let label = description.and_then(source_label).unwrap_or_else(|| {
        // Before the label named the sender: its agent type.
        description
            .and_then(|text| {
                text.strip_prefix(cookie_agent_protocol::LEGACY_AGENT_MESSAGE_DESCRIPTION_PREFIX)
            })
            .map(str::trim)
            .filter(|agent| !agent.is_empty())
            .map_or_else(
                || "from another agent".to_owned(),
                |agent| format!("from agent {agent}"),
            )
    });
    Some(MessageBlock {
        sent: false,
        peer: Some(*session_id),

        handle: None,
        label,
        text: agent_message_body(body).to_owned(),
    })
}

/// The [`MessageBlock`] a subagent's report is (its `<subagent_report>`,
/// `body`), from the subagent `session` when the client knows it: what it
/// said, without the element or the note for the model that closes it,
/// labelled with the subagent's handle and, unless it completed, how its
/// turn ended. An ACP agent's subagent gives free text instead: it is shown
/// whole, labelled as the message's `description` names the subagent.
fn subagent_report(
    session: Option<cookie_agent_protocol::SessionId>,
    description: Option<&str>,
    body: &str,
) -> MessageBlock {
    let parsed = body
        .trim()
        .strip_prefix("<subagent_report")
        .and_then(|rest| rest.split_once('\n'))
        .and_then(|(attributes, rest)| {
            let attributes = attributes.strip_suffix('>')?;
            let inner = rest.strip_suffix("</subagent_report>")?.trim_end();
            Some((attributes, inner))
        });
    let Some((attributes, inner)) = parsed else {
        return MessageBlock {
            sent: false,
            peer: session,

            handle: None,
            label: description
                .and_then(source_label)
                .unwrap_or_else(|| "from subagent".to_owned()),
            text: agent_message_body(body).to_owned(),
        };
    };
    let attribute = |name: &str| {
        let start = attributes.find(&format!("{name}=\""))? + name.len() + 2;
        let end = attributes[start..].find('"')?;
        Some(&attributes[start..start + end])
    };
    let mut label = match attribute("session_id") {
        Some(handle) => format!("from subagent {handle}"),
        None => "from subagent".to_owned(),
    };
    if let Some(status) = attribute("status").filter(|status| *status != "completed") {
        label.push_str(&format!(" ({status})"));
    }
    let text = match inner.rsplit_once("\n\n[subagent session ") {
        Some((text, note)) if note.ends_with(']') => text,
        _ => inner,
    };
    MessageBlock {
        sent: false,
        peer: session,

        handle: None,
        label,
        text: text.to_owned(),
    }
}

/// What an `<agent_message>` says, without its element, and the hint on
/// how to reply that closes it, without its brackets; any other text whole,
/// with no hint.
#[must_use]
pub fn agent_message_parts(text: &str) -> (&str, Option<&str>) {
    let Some(inner) = text
        .trim()
        .strip_prefix("<agent_message")
        .and_then(|rest| rest.split_once('\n'))
        .and_then(|(attributes, rest)| attributes.ends_with('>').then_some(rest))
        .and_then(|rest| rest.strip_suffix("</agent_message>"))
    else {
        return (text, None);
    };
    let inner = inner.trim_end();
    match inner.rsplit_once("\n\n[") {
        Some((body, hint))
            if hint.ends_with(']')
                && [
                    "use `send_message",
                    "reply in your final answer",
                    "reply immediately with",
                    // Before the hint read `reply immediately with …`.
                    "for an immediate answer",
                ]
                .iter()
                .any(|start| hint.starts_with(start)) =>
        {
            (body, hint.strip_suffix(']'))
        }
        _ => (inner, None),
    }
}

/// [`agent_message_parts`]' body.
#[must_use]
pub fn agent_message_body(text: &str) -> &str {
    agent_message_parts(text).0
}

/// The [`MessageBlock`] a call of cookie's `send_message` is, whoever made
/// it (a native agent, or an ACP agent through cookie's tools): what it
/// sent, and to whom. `None` for any other call, or one whose arguments do
/// not read as a message.
#[must_use]
pub fn sent_message(tool: &crate::ToolCallState) -> Option<MessageBlock> {
    let identity = &tool.presentation.tool;
    if identity.name != "send_message"
        || !matches!(
            identity.source,
            Some(cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::ToolSource::Base
            ))
        )
    {
        return None;
    }
    let arguments = serde_json::from_str::<serde_json::Value>(&tool.arguments).ok()?;
    let to = arguments.get("to")?.as_str()?.trim();
    let text = arguments.get("content")?.as_str()?;
    Some(MessageBlock {
        sent: true,
        peer: to.parse().ok(),
        handle: to
            .parse::<cookie_agent_protocol::SessionId>()
            .is_err()
            .then(|| to.to_owned()),
        label: format!("to {to}"),
        text: text.to_owned(),
    })
}

/// The [`MessageBlock`] the assistant child `child` is: a `send_message`
/// call's ([`sent_message`]).
#[must_use]
pub fn sent_message_child(
    state: &SessionState,
    child: &crate::AssistantChild,
) -> Option<MessageBlock> {
    match child {
        crate::AssistantChild::Tool { call_id } => sent_message(state.tools.get(call_id)?),
        _ => None,
    }
}

/// The [`MessageBubble`] a message between an ACP agent's sessions is, in a
/// session whose parent is `parent`: one it received from its parent. Any
/// other is a [`MessageBlock`] ([`session_message_block`]).
#[must_use]
pub fn session_message_bubble(
    message: &cookie_agent_protocol::AcpSessionMessage,
    parent: Option<cookie_agent_protocol::SessionId>,
) -> Option<MessageBubble> {
    if message.direction == cookie_agent_protocol::AcpMessageDirection::Sent
        || message.peer_session.is_some()
    {
        return None;
    }
    let peer = message.peer.as_deref().map(str::trim)?;
    let rest = peer.strip_prefix("parent")?;
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    Some(MessageBubble {
        sender: parent,
        label: match rest.trim() {
            "" => "from parent agent".to_owned(),
            named => format!("from parent {named}"),
        },
    })
}

/// The [`MessageBlock`] a message between an ACP agent's sessions is,
/// in a session whose parent is `parent`: any but one from its parent
/// (that one is a [`MessageBubble`]).
#[must_use]
pub fn session_message_block(
    message: &cookie_agent_protocol::AcpSessionMessage,
    parent: Option<cookie_agent_protocol::SessionId>,
) -> Option<MessageBlock> {
    if session_message_bubble(message, parent).is_some() {
        return None;
    }
    // A subagent's message to the agent is its report, as a native
    // subagent's is.
    if let (cookie_agent_protocol::AcpMessageDirection::Received, Some(child)) =
        (message.direction, message.peer_session)
    {
        let description = message
            .peer
            .as_deref()
            .map(|peer| peer.split_whitespace().collect::<Vec<_>>().join(" "))
            .filter(|peer| !peer.is_empty())
            .map(|peer| {
                format!(
                    "{}{}",
                    cookie_agent_protocol::AGENT_MESSAGE_DESCRIPTION_PREFIX,
                    cookie_agent_protocol::message_source(
                        cookie_agent_protocol::MessageSource::Child,
                        Some(&peer),
                        child,
                    )
                )
            });
        return Some(subagent_report(
            Some(child),
            description.as_deref(),
            &message.text,
        ));
    }
    let summary = agent_session_message_summary(message);
    Some(MessageBlock {
        sent: message.direction == cookie_agent_protocol::AcpMessageDirection::Sent,
        peer: None,

        handle: None,
        label: summary
            .strip_prefix("message ")
            .unwrap_or(&summary)
            .to_owned(),
        text: message.text.clone(),
    })
}

/// The one-line summary of a message between an ACP agent's sessions:
/// which way it went, and the other session.
pub fn agent_session_message_summary(message: &cookie_agent_protocol::AcpSessionMessage) -> String {
    let peer = message
        .peer
        .as_deref()
        .map(|peer| peer.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|peer| !peer.is_empty());
    let received = message.direction != cookie_agent_protocol::AcpMessageDirection::Sent;
    match (received, peer.as_deref()) {
        (true, Some("parent")) => "message from the parent session".to_owned(),
        (false, Some("parent")) => "message to the parent session".to_owned(),
        (true, Some(peer)) if peer.starts_with("parent agent ") => format!("message from {peer}"),
        (false, Some(peer)) if peer.starts_with("parent agent ") => format!("message to {peer}"),
        (true, Some(peer)) => format!("message from subagent {peer}"),
        (false, Some(peer)) => format!("message to subagent {peer}"),
        (true, None) => "message from another of the agent's sessions".to_owned(),
        (false, None) => "message to another of the agent's sessions".to_owned(),
    }
}

/// The one-line summary of an ACP agent's command that ended after running
/// in the background, as a background call's report reads: what it ran,
/// else its tool, and whether it is `settling`
/// ([`crate::SessionState::background_settling`]), said first as a long
/// command is cut off. A dropped one says that cookie stopped following it
/// instead of that it ended.
pub fn agent_background_ended_summary(
    ended: &cookie_agent_protocol::AcpBackgroundEnded,
    settling: bool,
) -> String {
    let what = ended
        .display
        .as_deref()
        .map(|display| display.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|display| !display.is_empty())
        .unwrap_or_else(|| ended.tool.clone());
    let state = if settling && ended.dropped.is_none() {
        " (settling)"
    } else {
        ""
    };
    let ended_how = match ended.dropped {
        None => "ended",
        Some(cookie_agent_protocol::AcpBackgroundDropped::Forgotten) => "forgotten",
        Some(cookie_agent_protocol::AcpBackgroundDropped::SessionReplaced) => "no longer followed",
    };
    format!("Background{state}: {what} {ended_how}")
}

/// What an opened row of an ACP agent's ended background command says
/// before the command itself: its tool, how long it ran until `ended_at`,
/// and how it exited when the agent said so, or why cookie stopped
/// following it.
pub fn agent_background_ended_details(
    ended: &cookie_agent_protocol::AcpBackgroundEnded,
    ended_at: jiff::Timestamp,
) -> String {
    let ran = ended_at
        .duration_since(ended.started_at)
        .unsigned_abs()
        .as_secs();
    let ran = match ran {
        0..60 => format!("{ran}s"),
        60..3600 => format!("{}m {}s", ran / 60, ran % 60),
        _ => format!("{}h {}m", ran / 3600, ran % 3600 / 60),
    };
    let exit = match (ended.dropped, &ended.signal, ended.exit_code) {
        (Some(cookie_agent_protocol::AcpBackgroundDropped::Forgotten), ..) => {
            "forgotten by the user; it may still run".to_owned()
        }
        (Some(cookie_agent_protocol::AcpBackgroundDropped::SessionReplaced), ..) => {
            "the agent's session was replaced, so its end is not reported; it may still run"
                .to_owned()
        }
        (None, Some(signal), _) => format!("ended by {signal}"),
        (None, None, Some(code)) => format!("exit code {code}"),
        (None, None, None) => "no exit code reported".to_owned(),
    };
    let ran = if ended.dropped.is_some() {
        format!("followed in the background for {ran}")
    } else {
        format!("ran in the background for {ran}")
    };
    format!("the agent's {} call · {ran} · {exit}", ended.tool)
}

/// The `format` of a window that records a compaction the server made
/// inside a turn (ChatGPT's in-stream compaction), as oven-sdk writes it
/// (`oven_sdk::replay::RESPONSES_COMPACTION_WINDOW_FORMAT`).
const IN_STREAM_WINDOW_FORMAT: &str = "oven.openai.responses.in_stream_compaction.v1";

/// One job of a compaction in progress, as its chip shows it
/// (`docs/site/specs/compaction-divider.md`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompactionJob {
    /// The provider-native call, whose window `provider` keeps.
    NativeWindow {
        provider: cookie_agent_protocol::ProviderId,
        done: bool,
    },
    /// The summary written beside a native call, for every other model.
    BackupSummary { done: bool },
    /// The summary, when it is all the compaction makes.
    Summary { done: bool },
}

/// The jobs of a compaction in progress from `source`, with the native
/// call `native` beside it, whose summary `landed` (it waits for its
/// checkpoint). An agent's own compaction shows none.
#[must_use]
pub fn compacting_jobs(
    source: &crate::CompactingSource,
    native: Option<&crate::NativeCompactionCall>,
    landed: bool,
) -> Vec<CompactionJob> {
    if matches!(source, crate::CompactingSource::Agent { .. }) {
        return Vec::new();
    }
    match native {
        Some(call) => vec![
            CompactionJob::NativeWindow {
                provider: call.model.provider_id.clone(),
                done: call.finished,
            },
            CompactionJob::BackupSummary { done: landed },
        ],
        None => vec![CompactionJob::Summary { done: landed }],
    }
}

/// What a compaction in progress pill says: `Compacting context`.
pub const COMPACTING_LABEL: &str = "Compacting context";

/// What follows [`COMPACTING_LABEL`] on the pill of a compaction in
/// progress: the context's size as it started, `elapsed` since, and the
/// `waiting` user messages held behind it, as `182k tokens · 12s · 1
/// message waits`.
#[must_use]
pub fn compacting_meta(
    tokens: Option<u64>,
    elapsed: std::time::Duration,
    waiting: usize,
) -> String {
    let mut parts = Vec::new();
    if let Some(tokens) = tokens {
        parts.push(format!("{} tokens", crate::format::compact_count(tokens)));
    }
    parts.push(crate::format::format_elapsed(elapsed));
    match waiting {
        0 => {}
        1 => parts.push("1 message waits".to_owned()),
        waiting => parts.push(format!("{waiting} messages wait")),
    }
    parts.join(" · ")
}

/// The chip text of a job of a compaction in progress, with `names` to
/// name its provider.
#[must_use]
pub fn compaction_job_text(job: &CompactionJob, names: &crate::ModelDisplayNames) -> String {
    match job {
        CompactionJob::NativeWindow { provider, .. } => {
            format!("{} native window", names.provider_label(provider))
        }
        CompactionJob::BackupSummary { .. } => "Backup summary".to_owned(),
        CompactionJob::Summary { .. } => "Writing summary".to_owned(),
    }
}

/// What a finished compaction's divider says on its pill.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompactionLabel {
    /// A compaction of cookie's own.
    Compacted,
    /// The server compacted inside a turn (in-stream compaction).
    ByServer,
    /// Made before the prompt cache expired, with the scheduled prompt
    /// that decided it (`docs/site/specs/cache-aware-idle.md` section 4.4).
    BeforeCacheExpiry { next_fire: Option<jiff::Timestamp> },
    /// A summary for the ACP agent `to` after `from`'s turns, which `from`
    /// wrote when `by_agent`.
    Handoff {
        from: cookie_agent_protocol::AgentId,
        to: cookie_agent_protocol::AgentId,
        by_agent: bool,
    },
}

/// What the session's current model continues from after a compaction,
/// as the chip below its divider says.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CompactionContinuation {
    /// The provider window `provider` keeps, which the current model can
    /// use.
    Window {
        provider: cookie_agent_protocol::ProviderId,
    },
    /// The compaction the server made inside a turn, which the current
    /// model can use.
    ServerCompaction,
    /// The summary, as the current model cannot use the window `provider`
    /// keeps for `window_model` (the session changed model, provider, or
    /// agent since).
    SummaryNotWindow {
        provider: cookie_agent_protocol::ProviderId,
        window_model: cookie_agent_protocol::ModelKey,
    },
    /// The summary, as the native call beside it at `provider` failed.
    SummaryNativeFailed {
        provider: cookie_agent_protocol::ProviderId,
    },
    /// The summary, the only thing the compaction made: no chip.
    Summary,
}

/// How the link to a finished compaction's summary reads, which opens it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SummaryLink {
    /// A summary the current model does not read: it reads the window.
    Backup,
    /// The summary the current model reads.
    Summary,
    /// No summary (a window alone, as builds before 1.29.0 wrote).
    None,
}

/// A finished compaction's divider: its pill, what the current model
/// continues from, and how its summary's link reads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompactionDivider {
    pub label: CompactionLabel,
    pub continuation: CompactionContinuation,
    pub summary: SummaryLink,
}

/// The divider of checkpoint `commit`, for a session whose current model is
/// `current` (`None` when the client does not know it, which reads as the
/// window's own), with `failed_native` the provider of a native call the
/// client saw fail beside it. A window serves only a model with its
/// provider ID and model ID; a variant change keeps it
/// (`docs/site/sessions/compaction.md`).
#[must_use]
pub fn compaction_divider(
    commit: &cookie_agent_protocol::ContextCheckpointCommit,
    current: Option<&cookie_agent_protocol::ModelSelection>,
    failed_native: Option<&cookie_agent_protocol::ProviderId>,
) -> CompactionDivider {
    use cookie_agent_protocol::ContextCheckpoint;
    let (window, has_summary) = match &commit.checkpoint {
        ContextCheckpoint::InternalSummary { native, .. } => {
            (native.as_ref().map(|native| &native.window), true)
        }
        ContextCheckpoint::NativeWindow { window } => (Some(window), false),
    };
    let by_server = window.is_some_and(|window| {
        window
            .payload()
            .get("format")
            .and_then(serde_json::Value::as_str)
            == Some(IN_STREAM_WINDOW_FORMAT)
    });
    let continuation = match window {
        Some(window) => {
            let scope = window.scope();
            let usable = current.is_none_or(|current| {
                current.model.provider_id() == scope.provider_id
                    && current.model.model_id() == scope.model_id
            });
            match (usable, by_server) {
                (true, true) => CompactionContinuation::ServerCompaction,
                (true, false) => CompactionContinuation::Window {
                    provider: scope.provider_id.clone(),
                },
                (false, _) => match cookie_agent_protocol::ModelKey::new(
                    scope.provider_id.clone(),
                    scope.model_id.clone(),
                ) {
                    Ok(window_model) => CompactionContinuation::SummaryNotWindow {
                        provider: scope.provider_id.clone(),
                        window_model,
                    },
                    Err(_) => CompactionContinuation::Summary,
                },
            }
        }
        None => match failed_native {
            Some(provider) => CompactionContinuation::SummaryNativeFailed {
                provider: provider.clone(),
            },
            None => CompactionContinuation::Summary,
        },
    };
    let summary = match (has_summary, &continuation) {
        (false, _) => SummaryLink::None,
        (
            true,
            CompactionContinuation::Window { .. } | CompactionContinuation::ServerCompaction,
        ) => SummaryLink::Backup,
        (true, _) => SummaryLink::Summary,
    };
    let label = match commit
        .reason
        .as_ref()
        .and_then(cookie_agent_protocol::Open::known)
    {
        Some(cookie_agent_protocol::CheckpointReason::CacheExpiry { next_fire, .. }) => {
            CompactionLabel::BeforeCacheExpiry {
                next_fire: *next_fire,
            }
        }
        // A switch to an ACP agent (`docs/site/specs/agent-switch-handoff.md`).
        Some(cookie_agent_protocol::CheckpointReason::AgentSwitch {
            from,
            to,
            summarized_by,
            ..
        }) => CompactionLabel::Handoff {
            from: from.clone(),
            to: to.clone(),
            by_agent: matches!(
                summarized_by,
                cookie_agent_protocol::HandoffSummarizer::Agent
            ),
        },
        None if by_server => CompactionLabel::ByServer,
        None => CompactionLabel::Compacted,
    };
    CompactionDivider {
        label,
        continuation,
        summary,
    }
}

/// The pill text of a finished compaction's divider: its label, and what
/// follows it (how much it shrank the context, and for one made before the
/// cache expired the scheduled prompt that decided it, in `zone`'s time).
#[must_use]
pub fn compaction_pill(
    label: &CompactionLabel,
    budgets: &cookie_agent_protocol::ContextCheckpointBudgets,
    zone: &jiff::tz::TimeZone,
) -> (String, String) {
    let mut meta = format!(
        "{} → {} tokens",
        crate::format::compact_count(budgets.input_tokens_before),
        crate::format::compact_count(budgets.input_tokens_after)
    );
    let text = match label {
        CompactionLabel::Compacted => "Context compacted".to_owned(),
        CompactionLabel::ByServer => "Compacted by the server".to_owned(),
        CompactionLabel::BeforeCacheExpiry { next_fire } => {
            if let Some(fire) = next_fire {
                let time = zone.to_datetime(*fire);
                meta.push_str(&format!(
                    " · next scheduled prompt {:02}:{:02}",
                    time.hour(),
                    time.minute()
                ));
            }
            "Compacted before the cache expired".to_owned()
        }
        CompactionLabel::Handoff { from, to, by_agent } => {
            if *by_agent {
                format!("Session summarized for {to} by {from}")
            } else {
                format!("Session summarized for {to}, after {from}")
            }
        }
    };
    (text, meta)
}

/// The chip under a finished compaction's divider and the muted note
/// beside it, naming the session's current model `current` (`None` when
/// unknown: the window's) with `names`; `None` for
/// [`CompactionContinuation::Summary`], which shows no chip.
#[must_use]
pub fn compaction_continuation_text(
    continuation: &CompactionContinuation,
    current: Option<&cookie_agent_protocol::ModelSelection>,
    names: &crate::ModelDisplayNames,
) -> Option<(String, Option<String>)> {
    let current = |fallback: Option<&cookie_agent_protocol::ModelKey>| {
        current
            .map(|current| &current.model)
            .or(fallback)
            .map_or_else(|| "The model".to_owned(), |key| names.short_label(key))
    };
    Some(match continuation {
        CompactionContinuation::Window { provider } => (
            format!(
                "{} continues from {}'s native window",
                current(None),
                names.provider_label(provider)
            ),
            None,
        ),
        CompactionContinuation::ServerCompaction => (
            format!("{} continues from the server's compaction", current(None)),
            None,
        ),
        CompactionContinuation::SummaryNotWindow {
            provider,
            window_model,
        } => (
            format!("{} continues from the summary", current(None)),
            Some(format!(
                "{}'s window is only for {}",
                names.provider_label(provider),
                names.short_label(window_model)
            )),
        ),
        CompactionContinuation::SummaryNativeFailed { provider } => (
            format!("{} continues from the summary", current(None)),
            Some(format!(
                "{}'s native compaction failed",
                names.provider_label(provider)
            )),
        ),
        CompactionContinuation::Summary => return None,
    })
}

/// The note that opens a backup summary's card: the current model, named
/// with `names`, does not read it.
#[must_use]
pub fn backup_summary_note(
    current: Option<&cookie_agent_protocol::ModelSelection>,
    names: &crate::ModelDisplayNames,
) -> String {
    let model = current.map_or_else(
        || "The model".to_owned(),
        |current| names.short_label(&current.model),
    );
    format!("Used if you switch to another model or agent. {model} doesn't read it.")
}

/// What a failed compaction's row says below its pill: why, and that the
/// session goes on at `tokens`, its size. Only the reason's first line.
#[must_use]
pub fn compaction_failed_note(reason: &str, tokens: Option<u64>) -> String {
    let reason = reason
        .lines()
        .next()
        .unwrap_or_default()
        .trim_end_matches('.');
    match tokens {
        Some(tokens) => format!(
            "{reason}. The session continues at {} tokens.",
            crate::format::compact_count(tokens)
        ),
        None => format!("{reason}. The session continues uncompacted."),
    }
}

/// The pill of a compaction of an ACP agent's own.
pub const AGENT_COMPACTION_HEADER: &str = "Compacted by the agent";

/// Who produced a message, as a person reads it.
pub fn producer_owner_label(owner: &ProducerOwner) -> String {
    match owner {
        ProducerOwner::External { source, name } => format!("{source} · {name}"),
        ProducerOwner::Delegation { invocation_id } => format!("delegation {invocation_id}"),
        ProducerOwner::Goal { .. } => "goal controller".to_owned(),
        ProducerOwner::GoalControl { .. } => "goal control".to_owned(),
        ProducerOwner::Agent { session_id } => format!("agent {session_id}"),
        ProducerOwner::Tool { tool_call_id } => format!("background call {tool_call_id}"),
        ProducerOwner::Subagent { session_id } => format!("subagent {session_id}"),
        ProducerOwner::AcpAgent {
            sender: Some(child),
            ..
        } => format!("subagent {child}"),
        ProducerOwner::AcpAgent { agent, .. } => format!("{agent}, on its own"),
        ProducerOwner::Restart {} => "daemon restart".to_owned(),
        ProducerOwner::Unknown => "unknown producer".to_owned(),
    }
}

pub fn producer_mode_label(mode: ProducerDeliveryMode) -> &'static str {
    match mode {
        ProducerDeliveryMode::Steer => "steer",
        ProducerDeliveryMode::Queue => "queue",
    }
}

pub fn goal_status_label(status: GoalStatus) -> &'static str {
    match status {
        GoalStatus::Active => "active",
        GoalStatus::Paused => "paused",
        GoalStatus::Blocked => "blocked",
        GoalStatus::Completed => "completed",
        GoalStatus::Cancelled => "cancelled",
    }
}

/// Whether the bar above the composer shows a goal in `status`: only while
/// it is still being pursued. A completed or cancelled goal stays reachable
/// through the goal details, not the bar.
pub fn goal_bar_shows(status: GoalStatus) -> bool {
    matches!(
        status,
        GoalStatus::Active | GoalStatus::Paused | GoalStatus::Blocked
    )
}

/// Wall time since activation. Keep the last elapsed time in terminal details;
/// active time includes waiting for background work. Clamp clock corrections.
#[must_use]
pub fn goal_elapsed(goal: &cookie_agent_protocol::GoalState, now: jiff::Timestamp) -> String {
    let end = if goal_bar_shows(goal.status) {
        now
    } else {
        goal.updated_at
    };
    let seconds = end
        .max(goal.started_at)
        .duration_since(goal.started_at)
        .unsigned_abs()
        .as_secs();
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        _ => format!("{}h {}m", seconds / 3600, seconds / 60 % 60),
    }
}

/// How many lines `text` has, as the collapsed rows count them.
pub fn display_line_count(text: &str) -> usize {
    text.split('\n').count()
}

/// A diagnostic row's title, its first line, and the lines after it that
/// fold behind the title (a provider's response body, say), when there are
/// any but blank ones.
pub fn event_title(text: &str) -> (&str, Option<&str>) {
    match text.split_once('\n') {
        Some((title, details)) => (
            title.strip_suffix('\r').unwrap_or(title),
            (!details.trim().is_empty()).then_some(details),
        ),
        None => (text, None),
    }
}

/// Whether a session counts as active in a session list: an approval or
/// a question waits for the user in it, it runs, it is held and waits for
/// the user to resume it, or it waits on a producer that will start its
/// next run (an active goal, a background call, a subagent, an external
/// producer).
pub fn session_is_active(session: &SessionMeta) -> bool {
    matches!(
        crate::activity::session_activity(session),
        crate::activity::SessionActivity::NeedsYou(_)
            | crate::activity::SessionActivity::Running
            | crate::activity::SessionActivity::Held(_)
            | crate::activity::SessionActivity::Waiting(_)
    )
}

/// Whether a session list shows a session in its first group: it is
/// active ([`session_is_active`]), or the user pinned it.
pub fn listed_first(session: &SessionMeta) -> bool {
    session.pinned || session_is_active(session)
}

/// The three groups of a session list, in display order.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum SessionSortGroup {
    Pinned,
    Attention,
    History,
}

fn session_finished(session: &SessionMeta) -> bool {
    use cookie_agent_protocol::SessionStatus;
    matches!(
        session.status,
        SessionStatus::Completed
            | SessionStatus::Failed
            | SessionStatus::Cancelled
            | SessionStatus::Interrupted
    )
}

/// Whether a session opened now may keep its finished-unread priority in
/// this view after it is marked read.
pub fn is_unread_finished(session: &SessionMeta) -> bool {
    session.unread && session_finished(session)
}

/// The incoming message that orders a session near the top of a list. With
/// no recorded message we use creation, never a newer output or tool event.
pub fn message_sort_time(session: &SessionMeta) -> jiff::Timestamp {
    session
        .last_incoming_message
        .unwrap_or_else(|| created_at(session))
}

/// The group and newest-first timestamp for a session, within its list or
/// among its siblings. `held_unread` identifies the unread finished session a
/// view opened: going read must not demote it until the view leaves it.
pub fn session_sort_key(
    session: &SessionMeta,
    held_unread: Option<cookie_agent_protocol::SessionId>,
) -> (SessionSortGroup, std::cmp::Reverse<jiff::Timestamp>) {
    let group = if session.pinned {
        SessionSortGroup::Pinned
    } else if session_is_active(session)
        || (session_finished(session)
            && (session.unread || held_unread == Some(session.session_id)))
    {
        SessionSortGroup::Attention
    } else {
        SessionSortGroup::History
    };
    let at = match group {
        SessionSortGroup::Pinned | SessionSortGroup::Attention => message_sort_time(session),
        SessionSortGroup::History => session.last_activity,
    };
    (group, std::cmp::Reverse(at))
}

/// Orders a session list with no view-local unread hold. Ties keep their
/// input order. The sessions may be held or borrowed.
pub fn order_sessions<S: std::borrow::Borrow<SessionMeta>>(sessions: &mut [S]) {
    sessions.sort_by_key(|session| session_sort_key(session.borrow(), None));
}

/// When a session was created: the time its UUIDv7 id carries, else, for
/// an id that carries none, its last event.
pub fn created_at(session: &SessionMeta) -> jiff::Timestamp {
    session
        .session_id
        .0
        .get_timestamp()
        .and_then(|stamp| {
            let (seconds, nanos) = stamp.to_unix();
            jiff::Timestamp::new(i64::try_from(seconds).ok()?, i32::try_from(nanos).ok()?).ok()
        })
        .unwrap_or(session.last_activity)
}

/// Orders siblings at every depth using the session list's groups. The
/// root keeps its place.
pub fn order_tree(tree: &mut cookie_agent_protocol::SessionTree) {
    order_tree_with_hold(tree, None);
}

/// [`order_tree`] with a view-local hold on a finished session it opened unread.
pub fn order_tree_with_hold(
    tree: &mut cookie_agent_protocol::SessionTree,
    held_unread: Option<cookie_agent_protocol::SessionId>,
) {
    tree.children
        .sort_by_key(|child| session_sort_key(&child.session, held_unread));
    for child in &mut tree.children {
        order_tree_with_hold(child, held_unread);
    }
}

/// The agent snapshot the system prompt row shows: the latest run's, else
/// the one the session was created with; and whether it is the run's.
pub fn system_prompt_source(state: &SessionState) -> Option<(&AgentSnapshot, bool)> {
    state
        .run_snapshot
        .as_deref()
        .map(|snapshot| (snapshot, true))
        .or_else(|| {
            state
                .creation_agent
                .as_deref()
                .map(|snapshot| (snapshot, false))
        })
}

/// Whether the session shows the system prompt row: not for an ACP agent's
/// own subagent, which runs on the prompt its agent gives it, never on the
/// agent document cookie composed (what it inherits of cookie's context
/// shows as its own row).
pub fn shows_system_prompt(state: &SessionState) -> bool {
    !state.acp.subagent
}

/// What cookie gave `snapshot`'s ACP agent when it started the agent's
/// latest session, which its system prompt row shows: its document's body
/// is only part of it. `None` for a model's snapshot, and before cookie has
/// given the agent any.
pub fn acp_system_prompt<'a>(
    state: &'a SessionState,
    snapshot: &AgentSnapshot,
) -> Option<&'a crate::AcpSystemPrompt> {
    state
        .acp
        .system_prompt
        .as_ref()
        .filter(|_| state.acp.agent.as_ref() == Some(&snapshot.agent))
}

/// The text the system prompt row shows for `snapshot`.
pub fn system_prompt_text<'a>(state: &'a SessionState, snapshot: &'a AgentSnapshot) -> &'a str {
    acp_system_prompt(state, snapshot).map_or(&snapshot.composed_prompt, |prompt| &prompt.text)
}

/// The system prompt row's title, after its icon and chevron:
/// `system prompt · primary (last run) · next: fast (42 lines)`, or for an
/// ACP agent `appended system prompt · claude (42 lines)`, or `system
/// prompt (sent as user message)` for one given its context ahead of its
/// first prompt. The next agent shows only when the draft's differs from
/// the snapshot's.
pub fn system_prompt_summary(
    state: &SessionState,
    snapshot: &AgentSnapshot,
    from_run: bool,
    draft_agent: Option<&AgentId>,
) -> String {
    let next = draft_agent
        .filter(|draft_agent| **draft_agent != snapshot.agent)
        .map(|draft_agent| format!(" · next: {draft_agent}"))
        .unwrap_or_default();
    let lines = display_line_count(system_prompt_text(state, snapshot));
    match acp_system_prompt(state, snapshot) {
        Some(prompt) => {
            let label = match prompt.appended {
                Some(true) => "appended system prompt",
                Some(false) => "system prompt (sent as user message)",
                None => "system prompt",
            };
            format!("{label} · {}{next} ({lines} lines)", snapshot.agent)
        }
        None => {
            let when = if from_run { "last run" } else { "at creation" };
            format!(
                "system prompt · {} ({when}){next} ({lines} lines)",
                snapshot.agent
            )
        }
    }
}

/// The tools row's title, after its icon and chevron: the tools of the
/// latest model request, or for an ACP agent the cookie tools its MCP
/// bridge offers beside the agent's own.
pub fn model_tools_summary(state: &SessionState, tools: &[String]) -> String {
    let summary = model_tools_counts(state, tools);
    match crate::exposure::groups_off(&state.tool_exposure) {
        0 => summary,
        1 => format!("{summary} · 1 group off"),
        off => format!("{summary} · {off} groups off"),
    }
}

fn model_tools_counts(state: &SessionState, tools: &[String]) -> String {
    if bridged_tools(state) {
        format!("cookie tools · {} offered to the agent", tools.len())
    } else if state.model_deferred_tools.is_empty() {
        format!("tools · {} available (last request)", tools.len())
    } else {
        let (provided, searchable) = model_tool_groups(state, tools);
        format!(
            "tools · {} provided, {} searchable (last request)",
            provided.len(),
            searchable.len()
        )
    }
}

/// The deferred tools prompt: every announcement since the latest
/// checkpoint, in order, as the model reads them; `None` before any.
pub fn deferred_tools_prompt(state: &SessionState) -> Option<String> {
    (!state.deferred_announcements.is_empty()).then(|| state.deferred_announcements.join("\n\n"))
}

/// Each of `tools`' group slot, by the order its group first appears among
/// them, so the clients colour a group's tools alike; a tool of no known
/// group shares the slot of the others like it.
pub fn tool_group_slots(state: &SessionState, tools: &[&str]) -> Vec<usize> {
    let mut groups = Vec::<Option<&str>>::new();
    tools
        .iter()
        .map(|tool| {
            let group = state.deferred_tool_groups.get(*tool).map(String::as_str);
            groups
                .iter()
                .position(|known| *known == group)
                .unwrap_or_else(|| {
                    groups.push(group);
                    groups.len() - 1
                })
        })
        .collect()
}

/// The latest request's tools split in two: the ones it provided (sent up
/// front, or deferred and loaded) and the ones it left searchable
/// (deferred, not loaded), each in the request's order.
pub fn model_tool_groups<'a>(
    state: &SessionState,
    tools: &'a [String],
) -> (Vec<&'a str>, Vec<&'a str>) {
    let deferred = state
        .model_deferred_tools
        .iter()
        .map(String::as_str)
        .collect::<std::collections::HashSet<_>>();
    tools
        .iter()
        .map(String::as_str)
        .partition(|tool| !deferred.contains(tool))
}

/// Whether the session's tools row lists what cookie offers an ACP agent
/// over its MCP bridge: its latest run is of the agent of its ACP session.
fn bridged_tools(state: &SessionState) -> bool {
    state.acp.agent.is_some()
        && state.run_snapshot.as_ref().map(|snapshot| &snapshot.agent) == state.acp.agent.as_ref()
}

/// A body cut to the bounds an opened row shows: its lines, control
/// characters but tabs shown as U+FFFD, and how many lines did not fit.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BoundedText {
    pub lines: Vec<String>,
    pub omitted_lines: usize,
}

/// `text` within `max_lines` lines and `max_bytes` bytes: whole lines,
/// then the part of the line the bytes run out in. The lines past the
/// bounds, and a line cut short, count as omitted.
pub fn bounded_text(text: &str, max_lines: usize, max_bytes: usize) -> BoundedText {
    let mut bounded = BoundedText::default();
    let mut bytes = 0usize;
    let mut whole = 0usize;
    let mut total = 0usize;
    for line in text.split('\n') {
        total += 1;
        if bounded.lines.len() >= max_lines || bytes >= max_bytes {
            continue;
        }
        let mut shown = String::with_capacity(line.len().min(max_bytes - bytes));
        let mut complete = true;
        for character in line.chars() {
            let character = if character.is_control() && character != '\t' {
                '\u{FFFD}'
            } else {
                character
            };
            if bytes + shown.len() + character.len_utf8() > max_bytes {
                complete = false;
                break;
            }
            shown.push(character);
        }
        if complete {
            bytes += shown.len();
            whole += 1;
            bounded.lines.push(shown);
        } else {
            if !shown.is_empty() {
                bounded.lines.push(shown);
            }
            bytes = max_bytes;
        }
    }
    bounded.omitted_lines = total - whole;
    bounded
}

/// The tools the opened tools row lists: as many as fit
/// [`MAX_EXPANDED_BODY_BYTES`] joined with `, `, as the TUI's line does,
/// and how many more there are.
pub fn bounded_tools<T: AsRef<str>>(tools: &[T]) -> (&[T], usize) {
    let mut bytes = 0usize;
    let mut shown = 0usize;
    for tool in tools {
        let next = bytes + tool.as_ref().len() + if shown == 0 { 0 } else { 2 };
        if next > MAX_EXPANDED_BODY_BYTES {
            break;
        }
        bytes = next;
        shown += 1;
    }
    (&tools[..shown], tools.len() - shown)
}

#[cfg(test)]
mod tests {
    use cookie_agent_protocol::{ProducerDeliveryMode, ProducerOwner};

    use super::*;

    #[test]
    fn a_producer_summary_prefers_the_description() {
        let owner = ProducerOwner::GoalControl {
            goal_id: cookie_agent_protocol::GoalId::new_v7(),
        };
        assert_eq!(
            producer_summary(
                &owner,
                ProducerDeliveryMode::Queue,
                Some("  build\n failed ")
            ),
            "build failed"
        );
        assert_eq!(
            producer_summary(&owner, ProducerDeliveryMode::Steer, Some(" ")),
            "goal control · steer"
        );
    }

    #[test]
    fn bodies_keep_within_their_line_and_byte_bounds() {
        assert_eq!(
            bounded_text("a\nb\nc", 2, 100),
            BoundedText {
                lines: vec!["a".into(), "b".into()],
                omitted_lines: 1
            }
        );
        // The bytes run out inside the second line: its start shows, and
        // it counts as omitted.
        assert_eq!(
            bounded_text("abc\ndefg\nh", 10, 5),
            BoundedText {
                lines: vec!["abc".into(), "de".into()],
                omitted_lines: 2
            }
        );
        assert_eq!(
            bounded_text("tab\there\u{7}", 10, 100).lines,
            ["tab\there\u{FFFD}"]
        );
        assert_eq!(bounded_text("", 1, 1).lines, [""]);
    }

    #[test]
    fn the_tools_row_lists_what_fits_its_bytes() {
        let tools = vec!["read".to_owned(), "bash".to_owned()];
        assert_eq!(bounded_tools(&tools), (&tools[..], 0));
        let many = (0..2000)
            .map(|index| format!("tool_{index:04}"))
            .collect::<Vec<_>>();
        let (shown, omitted) = bounded_tools(&many);
        // Each name is 9 bytes, then 2 for the separator.
        assert_eq!(shown.len(), (MAX_EXPANDED_BODY_BYTES + 2) / 11);
        assert_eq!(shown.len() + omitted, many.len());
        let mut state = SessionState::default();
        assert_eq!(
            model_tools_summary(&state, &tools),
            "tools · 2 available (last request)"
        );
        // A request that deferred tools splits them.
        let with_deferred = vec![
            "read".to_owned(),
            "chrome_click".to_owned(),
            "bash".to_owned(),
        ];
        state.model_deferred_tools = vec!["chrome_click".to_owned()].into();
        assert_eq!(
            model_tools_summary(&state, &with_deferred),
            "tools · 2 provided, 1 searchable (last request)"
        );
        assert_eq!(
            model_tool_groups(&state, &with_deferred),
            (vec!["read", "bash"], vec!["chrome_click"])
        );
        // An ACP agent's run lists the tools cookie's bridge offers it.
        let claude = AgentId::new("claude").unwrap();
        state.acp.agent = Some(claude.clone());
        state.run_snapshot = Some(Box::new(snapshot_of(claude)));
        assert_eq!(
            model_tools_summary(&state, &tools),
            "cookie tools · 2 offered to the agent"
        );
    }

    fn snapshot_of(agent: AgentId) -> AgentSnapshot {
        AgentSnapshot {
            agent,
            mode: cookie_agent_protocol::AgentMode::Primary,
            description: "Test primary agent".into(),
            document_source: cookie_agent_protocol::AgentDocumentSource::User,
            document_fingerprint: cookie_agent_protocol::Sha256Digest::of_bytes(b"document"),
            composed_prompt: "one\ntwo".into(),
            prompt_fingerprint: cookie_agent_protocol::Sha256Digest::of_bytes(b"prompt"),
            max_output_tokens: 0,
            permissions: Vec::new(),
            delegation: None,
            fallback_chain: Vec::new(),
            selected_suffix_start: 0,
            exposure: Default::default(),
        }
    }

    #[test]
    fn the_system_prompt_row_names_its_agent_and_the_next() {
        let state = SessionState::default();
        let snapshot = snapshot_of(AgentId::new("primary").unwrap());
        let fast = AgentId::new("fast").unwrap();
        assert_eq!(
            system_prompt_summary(&state, &snapshot, true, Some(&snapshot.agent)),
            "system prompt · primary (last run) (2 lines)"
        );
        assert_eq!(
            system_prompt_summary(&state, &snapshot, false, Some(&fast)),
            "system prompt · primary (at creation) · next: fast (2 lines)"
        );
    }

    #[test]
    fn an_acp_agents_system_prompt_row_shows_what_its_session_was_given() {
        let claude = AgentId::new("claude").unwrap();
        let snapshot = snapshot_of(claude.clone());
        let mut state = SessionState::default();
        // Before cookie gives the agent anything, its document's body.
        assert_eq!(system_prompt_text(&state, &snapshot), "one\ntwo");
        state.acp.agent = Some(claude);
        state.acp.system_prompt = Some(crate::AcpSystemPrompt {
            text: "body\n\n<tool_instructions>\n\n<available_skills>".into(),
            appended: Some(true),
        });
        assert_eq!(
            system_prompt_text(&state, &snapshot),
            "body\n\n<tool_instructions>\n\n<available_skills>"
        );
        assert!(system_prompt_summary(&state, &snapshot, true, None).ends_with("(5 lines)"));
        // Another agent's snapshot is not what the ACP session was given.
        let primary = snapshot_of(AgentId::new("primary").unwrap());
        assert_eq!(system_prompt_text(&state, &primary), "one\ntwo");
    }

    /// A session created at `at`, which is also its last event.
    fn session(name: &str, status: &str, at: &str) -> SessionMeta {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let millis = at
            .parse::<jiff::Timestamp>()
            .expect("timestamp")
            .as_millisecond();
        let tail = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let id = format!(
            "{:08x}-{:04x}-7000-8000-{tail:012x}",
            millis >> 16,
            millis & 0xffff
        );
        serde_json::from_value(serde_json::json!({
            "session_id": id,
            "origin": {"type": "root"},
            "short_id": name,
            "cwd_identity": "/w",
            "title": null,
            "last_agent_activity": null,
            "creation_selection": {
                "agent": "primary",
                "model": {"model": "custom.local/test", "variant": null},
            },
            "runtime_revision": format!("sha256:{}", "1".repeat(64)),
            "catalog_revision": format!("sha256:{}", "2".repeat(64)),
            "provider_state_revision": format!("sha256:{}", "3".repeat(64)),
            "model_revision": format!("sha256:{}", "4".repeat(64)),
            "agent_revision": format!("sha256:{}", "5".repeat(64)),
            "recipe_registry_revision": format!("sha256:{}", "6".repeat(64)),
            "manifest_revision": format!("sha256:{}", "7".repeat(64)),
            "title_updated_seq": 0,
            "last_event_seq": 1,
            "last_activity": at,
            "status": status,
            "skipped_events": [],
        }))
        .expect("session meta")
    }

    #[test]
    fn attention_uses_incoming_messages_not_output_or_outgoing_delegation() {
        // The newer output and outgoing delegation on `busy` don't count.
        let mut busy = session("busy", "running", "2026-10-20T08:00:00Z");
        busy.last_incoming_message = Some("2026-10-20T09:00:00Z".parse().unwrap());
        busy.last_agent_activity = Some("2026-10-20T12:00:00Z".parse().unwrap());
        busy.last_activity = "2026-10-20T12:30:00Z".parse().unwrap();
        let mut unread = session("unread", "completed", "2026-10-20T07:00:00Z");
        unread.unread = true;
        unread.last_incoming_message = Some("2026-10-20T11:00:00Z".parse().unwrap());
        let mut unknown = session("unknown", "running", "2026-10-20T10:00:00Z");
        unknown.last_activity = "2026-10-20T13:00:00Z".parse().unwrap();
        let read = session("read", "completed", "2026-10-20T14:00:00Z");
        let mut sessions = vec![busy, read, unknown, unread];
        order_sessions(&mut sessions);
        assert_eq!(names(&sessions), ["unread", "unknown", "busy", "read"]);
    }

    #[test]
    fn roots_waiting_on_background_work_sort_with_running_roots_by_message() {
        use cookie_agent_protocol::WaitingOn;

        let mut background = session("background", "completed", "2026-10-20T06:00:00Z");
        background.waiting_on = vec![WaitingOn::BackgroundCall];
        background.last_incoming_message = Some("2026-10-20T09:00:00Z".parse().unwrap());
        let mut subagent = session("subagent", "completed", "2026-10-20T07:00:00Z");
        subagent.waiting_on = vec![WaitingOn::Subagent];
        subagent.last_incoming_message = Some("2026-10-20T11:00:00Z".parse().unwrap());
        subagent.last_activity = "2026-10-20T11:30:00Z".parse().unwrap();
        let mut running = session("running", "running", "2026-10-20T08:00:00Z");
        running.last_incoming_message = Some("2026-10-20T10:00:00Z".parse().unwrap());
        running.last_activity = "2026-10-20T12:00:00Z".parse().unwrap();
        let history = session("finished", "completed", "2026-10-20T13:00:00Z");
        let mut sessions = vec![background, history, running, subagent];
        order_sessions(&mut sessions);
        assert_eq!(
            names(&sessions),
            ["subagent", "running", "background", "finished"]
        );

        sessions[0].waiting_on.clear();
        order_sessions(&mut sessions);
        assert_eq!(
            names(&sessions),
            ["running", "background", "finished", "subagent"]
        );
    }

    #[test]
    fn an_opened_unread_result_keeps_attention_until_the_view_leaves() {
        let mut result = session("result", "completed", "2026-10-20T08:00:00Z");
        result.last_incoming_message = Some("2026-10-20T09:00:00Z".parse().unwrap());
        result.last_activity = "2026-10-20T12:30:00Z".parse().unwrap();
        result.unread = true;
        assert!(is_unread_finished(&result));
        let before_open = session_sort_key(&result, None);
        result.unread = false;
        assert!(!is_unread_finished(&result));
        assert_eq!(
            session_sort_key(&result, Some(result.session_id)),
            before_open
        );
        assert_eq!(
            session_sort_key(&result, None),
            (
                SessionSortGroup::History,
                std::cmp::Reverse(result.last_activity)
            )
        );
    }

    #[test]
    fn pins_ignore_state_and_history_uses_the_last_event() {
        let mut pinned = session("pin", "completed", "2026-10-20T07:00:00Z");
        pinned.pinned = true;
        pinned.last_incoming_message = Some("2026-10-20T11:00:00Z".parse().unwrap());
        let mut running_pin = session("running pin", "running", "2026-10-20T10:00:00Z");
        running_pin.pinned = true;
        running_pin.last_activity = "2026-10-20T12:30:00Z".parse().unwrap();
        let mut old = session("old", "completed", "2026-10-20T06:00:00Z");
        old.last_activity = "2026-10-20T14:00:00Z".parse().unwrap();
        let recent = session("recent", "completed", "2026-10-20T13:00:00Z");
        let mut sessions = vec![running_pin, old, recent, pinned];
        order_sessions(&mut sessions);
        assert_eq!(names(&sessions), ["pin", "running pin", "old", "recent"]);
    }

    fn names(sessions: &[SessionMeta]) -> Vec<&str> {
        sessions
            .iter()
            .map(|session| session.short_id.as_deref().unwrap())
            .collect()
    }

    #[test]
    fn subagents_come_in_the_session_list_order_at_every_depth() {
        let node = |meta: SessionMeta, children: Vec<cookie_agent_protocol::SessionTree>| {
            cookie_agent_protocol::SessionTree {
                session: meta,
                children,
            }
        };
        let mut tree = node(
            session("root", "running", "2026-10-20T12:00:00Z"),
            vec![
                node(
                    session("done", "completed", "2026-10-20T11:00:00Z"),
                    Vec::new(),
                ),
                node(
                    session("old-running", "running", "2026-10-20T08:00:00Z"),
                    vec![
                        node(
                            session("deep-done", "completed", "2026-10-20T09:00:00Z"),
                            Vec::new(),
                        ),
                        node(
                            session("deep-running", "running", "2026-10-20T07:00:00Z"),
                            Vec::new(),
                        ),
                    ],
                ),
                node(
                    session("newer-done", "failed", "2026-10-20T11:30:00Z"),
                    Vec::new(),
                ),
            ],
        );
        order_tree(&mut tree);
        let names = |tree: &cookie_agent_protocol::SessionTree| {
            tree.children
                .iter()
                .map(|child| child.session.short_id.clone().unwrap_or_default())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&tree), ["old-running", "newer-done", "done"]);
        assert_eq!(names(&tree.children[0]), ["deep-running", "deep-done"]);
    }

    #[test]
    fn pinned_sessions_come_first_then_active_ones_then_the_rest_newest_first() {
        let mut sessions = vec![
            session("old-idle", "idle", "2026-10-20T08:00:00Z"),
            session("old-running", "running", "2026-10-20T07:00:00Z"),
            session("new-failed", "failed", "2026-10-20T12:00:00Z"),
            session("tie-a", "completed", "2026-10-20T10:00:00Z"),
            session("new-running", "running", "2026-10-20T11:00:00Z"),
            session("tie-b", "cancelled", "2026-10-20T10:00:00Z"),
            {
                // Waiting on a producer counts as active, under the newer
                // running sessions but above every idle one.
                let mut waiting = session("old-waiting", "idle", "2026-10-20T06:00:00Z");
                waiting.waiting_on = vec![cookie_agent_protocol::WaitingOn::Goal];
                waiting
            },
            {
                // A pinned one leads, whatever its status and age.
                let mut pinned = session("old-pinned", "completed", "2026-10-20T06:30:00Z");
                pinned.pinned = true;
                pinned
            },
        ];
        order_sessions(&mut sessions);
        let names = sessions
            .iter()
            .map(|session| session.short_id.as_deref().unwrap_or_default())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "old-pinned",
                "new-running",
                "old-running",
                "old-waiting",
                "new-failed",
                "tie-a",
                "tie-b",
                "old-idle"
            ]
        );
    }

    #[test]
    fn every_kind_of_subagent_report_is_the_same_row_linked_to_the_subagent() {
        use cookie_agent_protocol::{AcpMessageDirection, AcpSessionMessage, AgentId, SessionId};
        let child = SessionId::new_v7();
        let native = ProducerOwner::Subagent { session_id: child };
        let acp = ProducerOwner::AcpAgent {
            agent: AgentId::new("claude").expect("agent"),
            sender: Some(child),
        };
        assert_eq!(native.subagent_report_child(), Some(child));
        assert_eq!(acp.subagent_report_child(), Some(child));
        assert_eq!(producer_owner_label(&native), producer_owner_label(&acp));
        let parent = Some(SessionId::new_v7());
        for session_parent in [None, parent] {
            // Neither is a bubble.
            assert!(producer_bubble(&native, None, session_parent).is_none());
            assert!(
                producer_bubble(&acp, Some("Message from subagent reviewer"), session_parent)
                    .is_none()
            );
            // Both are a block of the same kind, whose text is what the
            // subagent said and which links to it.
            let native_block = received_message(
                &native,
                Some("Subagent: reviewer finished"),
                session_parent,
                "<subagent_report session_id=\"reviewer\" status=\"completed\">\nAll checks passed.\n</subagent_report>",
            )
            .expect("a block");
            let acp_block = received_message(
                &acp,
                Some("Message from subagent reviewer"),
                session_parent,
                "All checks passed.",
            )
            .expect("a block");
            assert_eq!(native_block.peer, Some(child));
            assert_eq!(acp_block.peer, Some(child));
            assert_eq!(native_block.text, acp_block.text);
            assert_eq!(native_block.label, acp_block.label);
        }
        // Mid-turn, a message the agent received from its subagent is the
        // same block; one sent to it, or from another peer, is not.
        let message = |direction, peer_session| AcpSessionMessage {
            direction,
            peer: Some("reviewer".to_owned()),
            peer_session,
            text: "All checks passed.".to_owned(),
        };
        let block =
            session_message_block(&message(AcpMessageDirection::Received, Some(child)), parent)
                .expect("a block");
        assert_eq!(block.peer, Some(child));
        assert_eq!(block.text, "All checks passed.");
        assert!(block.label.starts_with("from subagent"));
        assert!(
            session_message_bubble(&message(AcpMessageDirection::Received, Some(child)), parent)
                .is_none()
        );
        let sent = session_message_block(&message(AcpMessageDirection::Sent, Some(child)), parent)
            .expect("a block");
        assert!(sent.sent);
        assert_eq!(sent.peer, None);
        let other = session_message_block(&message(AcpMessageDirection::Received, None), parent)
            .expect("a block");
        assert_eq!(other.peer, None);
    }

    #[test]
    fn an_acp_agents_message_links_to_the_subagent_that_sent_it_else_to_the_parent() {
        use cookie_agent_protocol::{AgentId, SessionId};
        let agent = AgentId::new("claude").expect("agent");
        let (parent, child) = (SessionId::new_v7(), SessionId::new_v7());
        let from_child = ProducerOwner::AcpAgent {
            agent: agent.clone(),
            sender: Some(child),
        };
        let description = Some("Message from subagent reviewer");
        // A subagent's report is a block linked to the subagent, in a root
        // session and in one that has a parent.
        for session_parent in [None, Some(parent)] {
            assert!(producer_bubble(&from_child, description, session_parent).is_none());
            let block = received_message(&from_child, description, session_parent, "done")
                .expect("a block");
            assert_eq!(block.peer, Some(child));
            assert_eq!(block.text, "done");
        }
        // A root session's message from a session the daemon cannot name.
        let unknown = ProducerOwner::AcpAgent {
            agent: agent.clone(),
            sender: None,
        };
        let description = Some("Message from another agent session");
        assert!(producer_bubble(&unknown, description, None).is_none());
        let block = received_message(&unknown, description, None, "done").expect("a block");
        assert_eq!(block.peer, None);
        let from_parent = ProducerOwner::AcpAgent {
            agent,
            sender: None,
        };
        let bubble = producer_bubble(
            &from_parent,
            Some("Message from parent agent explore_1a2b3c4d"),
            Some(parent),
        )
        .expect("a bubble");
        assert_eq!(bubble.sender, Some(parent));
        assert!(
            received_message(
                &from_parent,
                Some("Message from parent agent explore_1a2b3c4d"),
                Some(parent),
                "task"
            )
            .is_none()
        );
    }
}
