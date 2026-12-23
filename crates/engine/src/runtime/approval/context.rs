//! The approval reviewer's conversation (`docs/site/specs/approval-reviewer.md`
//! sections 4 and 7).
//!
//! Each session has one append-only reviewer conversation: a `user` turn per
//! review, holding what happened since the previous review and the request
//! block of the call under review, and an `assistant` turn holding each
//! earlier verdict. It is kept in the reviewer's own log, a hidden child
//! session ([`thread`]; `docs/site/specs/forever-sessions.md` section 5.5),
//! which holds each turn as it was sent, so a restart sends the same bytes
//! and the provider's cache keeps hitting.
//!
//! A review is a cut in the log at its call's `approval_requested`. Every
//! entry has one position in the log, and the turn of review `k` holds the
//! entries positioned after cut `k - 1` and up to cut `k`, rendered only
//! from events before its position:
//!
//! - a user message at its `user_input_submitted`, or at the
//!   `producer_message_consumed` that put a message into the agent's
//!   history;
//! - a tool call at its `tool_call_terminated`, when its outcome is known;
//! - a user's answer to an escalated call at its `approval_finalized`.
//!
//! A review whose reviewer failed leaves no verdict, so it is no turn: its
//! entries fall into the next review's turn.

use std::{
    borrow::Cow,
    collections::{BTreeSet, HashMap},
    fmt::Write as _,
};

#[cfg(test)]
mod reference;
pub(in crate::runtime) mod thread;

#[cfg(test)]
pub(in crate::runtime) use reference::render;

use cookie_agent_protocol::{
    ApprovalInternalDecisionKind, ApprovalRequest, PermissionAction, ProducerOwner,
    ReviewerOmitted, RunId, SessionId, StoredEvent, ToolSource, ToolTerminationOutcome,
};
use serde_json::Value;

use crate::runtime::{Event, approval::flow::escape_untrusted};

/// Tokens a message entry keeps (section 4.2).
pub(in crate::runtime) const MESSAGE_TOKEN_CAP: usize = 2_000;
/// Tokens a trajectory entry keeps (section 4.4).
pub(in crate::runtime) const TRAJECTORY_TOKEN_CAP: usize = 300;
/// Tokens the project's instructions keep (section 4.5).
pub(in crate::runtime) const AGENTS_MD_TOKEN_CAP: usize = 4_000;
/// Tokens a `write` content or an `edit` string of the call under review
/// keeps (section 4.6).
pub(in crate::runtime) const REQUEST_STRING_TOKEN_CAP: usize = 16_000;
/// Lines of a `write` content a trajectory entry keeps.
const WRITE_LINES: usize = 20;
/// Lines of each `edit` string a trajectory entry keeps.
const EDIT_LINES: usize = 10;

/// The longest reason a verdict keeps, in characters (section 7).
pub(in crate::runtime) const MAX_REASON_CHARS: usize =
    cookie_agent_protocol::MAX_APPROVAL_RATIONALE_CHARS;

/// Tools that only read; the trajectory leaves their calls out (section
/// 4.4).
const READ_ONLY_TOOLS: &[&str] = &[
    "read",
    "glob",
    "grep",
    "list",
    "ls",
    "read_artifact",
    "list_runtimes",
    "list_agents",
    "cron_list",
    "memory_search",
    "memory_read",
    "goal_read",
    "read_subagent_result",
    "list_subagents",
    "skill",
];

/// The origin a delegated session's instructions from its parent carry.
const DELEGATION_ORIGIN: &str = "engine:delegation";

/// The fixed text of the request block (section 4.6), which keeps the
/// output contract out of reach of a custom `approval.md`.
pub(in crate::runtime) const REQUEST_OPEN: &str = "<approval_request>\n";
pub(in crate::runtime) const REQUEST_CLOSE: &str = "</approval_request>";
pub(in crate::runtime) const REQUEST_CALL_INTRO: &str = "The agent requests this tool call:\n";
pub(in crate::runtime) const REQUEST_CONTRACT: &str = "Evaluate only this call. Return strict JSON only:\n{\"decision\":\"allow\"|\"deny\"|\"ask\",\"reason\":\"<one sentence>\"}\n";
pub(in crate::runtime) const MEMORY_RUBRIC_OPEN: &str = "<memory_rubric>\nThe tool call changes memory. The agent was told to keep memory by this rubric; deny a change that fails it.\n\n";
pub(in crate::runtime) const MEMORY_RUBRIC_CLOSE: &str = "\n</memory_rubric>\n";

/// Roughly how many tokens `text` takes: a byte count over four, the
/// engine's usual estimate.
pub(in crate::runtime) fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

/// `text` within `max_tokens`: a longer text keeps its head and tail
/// around a `[… N tokens omitted …]` marker.
pub(in crate::runtime) fn cap_tokens(text: &str, max_tokens: usize) -> Cow<'_, str> {
    let max_bytes = max_tokens.saturating_mul(4);
    if text.len() <= max_bytes {
        return Cow::Borrowed(text);
    }
    let half = max_bytes / 2;
    let mut head = half;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - half;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    let omitted = estimate_tokens(&text[head..tail]);
    Cow::Owned(format!(
        "{}[… {omitted} tokens omitted …]{}",
        &text[..head],
        &text[tail..]
    ))
}

/// The first `lines` lines of `text`, and how many more there are.
fn first_lines(text: &str, lines: usize) -> String {
    let total = text.lines().count();
    let mut kept = text.lines().take(lines).collect::<Vec<_>>().join("\n");
    if total > lines {
        let _ = write!(kept, "\n[… {} more lines]", total - lines);
    }
    kept
}

/// `value` with every object's keys sorted, so equal arguments render
/// equal bytes.
pub(in crate::runtime) fn canonical_json(value: &Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.iter().map(canonical_json).collect()),
        Value::Object(values) => {
            let mut keys = values.keys().collect::<Vec<_>>();
            keys.sort_unstable();
            Value::Object(
                keys.into_iter()
                    .map(|key| (key.clone(), canonical_json(&values[key])))
                    .collect(),
            )
        }
        _ => value.clone(),
    }
}

/// A reviewer's answer, as the conversation records it and the parser
/// reads it (section 7).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Verdict {
    pub(crate) decision: ApprovalInternalDecisionKind,
    pub(crate) reason: Option<String>,
}

impl Verdict {
    /// The verdict as the assistant turn that records it: canonical JSON,
    /// so a restart renders the same bytes.
    pub(in crate::runtime) fn render(&self) -> String {
        let decision = match self.decision {
            ApprovalInternalDecisionKind::Allow => "allow",
            ApprovalInternalDecisionKind::Deny => "deny",
            ApprovalInternalDecisionKind::Ask | ApprovalInternalDecisionKind::Escalate => "ask",
        };
        let mut text = format!("{{\"decision\":\"{decision}\"");
        if let Some(reason) = &self.reason {
            let _ = write!(
                text,
                ",\"reason\":{}",
                serde_json::to_string(reason).expect("a string serializes")
            );
        }
        text.push('}');
        text
    }
}

/// Reads a reviewer's reply: `{"decision":…}` with an optional `reason`,
/// cut to [`MAX_REASON_CHARS`] (section 7). It forgives what small models
/// add around the verdict: a code fence or text around the object, other
/// members, and the decision's case.
pub(crate) fn parse_verdict(value: &str) -> Option<Verdict> {
    #[derive(serde::Deserialize)]
    struct Reply {
        decision: String,
        #[serde(default)]
        reason: Option<String>,
    }
    let value = value.trim();
    let reply = serde_json::from_str::<Reply>(value).ok().or_else(|| {
        // The outermost object, whatever surrounds it.
        let start = value.find('{')?;
        let end = value.rfind('}')?;
        serde_json::from_str::<Reply>(value.get(start..=end)?).ok()
    })?;
    let decision = match reply.decision.trim().to_ascii_lowercase().as_str() {
        "allow" => ApprovalInternalDecisionKind::Allow,
        "deny" => ApprovalInternalDecisionKind::Deny,
        "ask" => ApprovalInternalDecisionKind::Ask,
        _ => return None,
    };
    Some(Verdict {
        decision,
        reason: reply.reason.as_deref().and_then(clean_reason),
    })
}

/// `reason` as clients show it: control characters become spaces, blank
/// runs collapse, and it is cut to [`MAX_REASON_CHARS`]. A blank reason is
/// none.
pub(super) fn clean_reason(reason: &str) -> Option<String> {
    let cleaned = reason
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        return None;
    }
    Some(cleaned.chars().take(MAX_REASON_CHARS).collect())
}

/// What a delegated session's conversation opens with, from its root and
/// ancestors (section 4.3): rendered entries, and the root's instructions.
#[derive(Clone, Debug, Default)]
pub(in crate::runtime) struct Inherited {
    pub(in crate::runtime) entries: Vec<String>,
    /// The root's messages left out of `entries`, which no budget keeps.
    pub(in crate::runtime) omitted: Option<ReviewerOmitted>,
    pub(in crate::runtime) agents_md: Option<String>,
}

/// The reviewer conversation of one session, up to the call under review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(in crate::runtime) struct Conversation {
    /// Each earlier review: its `user` turn and the verdict that answered
    /// it.
    pub(in crate::runtime) reviews: Vec<(String, String)>,
    /// The `user` turn of the call under review.
    pub(in crate::runtime) request: String,
}

impl Conversation {
    /// The model history: the policy as the system turn, then the
    /// alternating turns.
    pub(in crate::runtime) fn history(&self, system_prompt: String) -> Vec<oven_sdk::HistoryTurn> {
        let mut history = vec![oven_sdk::HistoryTurn::system(oven_sdk::SystemMessage::new(
            vec![oven_sdk::SystemPart::Text(oven_sdk::TextPart::new(
                system_prompt,
            ))],
        ))];
        for (request, verdict) in &self.reviews {
            history.push(user_turn(request.clone()));
            history.push(oven_sdk::HistoryTurn::assistant(
                oven_sdk::CompletedTurn::new(
                    oven_sdk::AssistantMessage::new(vec![oven_sdk::AssistantPart::Text(
                        oven_sdk::TextPart::new(verdict.clone()),
                    )]),
                    oven_sdk::Finish::new(oven_sdk::Usage::default(), oven_sdk::FinishReason::Stop),
                ),
            ));
        }
        history.push(user_turn(self.request.clone()));
        history
    }
}

fn user_turn(text: String) -> oven_sdk::HistoryTurn {
    oven_sdk::HistoryTurn::user(oven_sdk::UserMessage::new(vec![oven_sdk::InputPart::Text(
        oven_sdk::TextPart::new(text),
    )]))
}

/// What the log says about one tool call.
#[derive(Debug, Default)]
pub(in crate::runtime) struct CallFacts {
    name: Option<String>,
    source: Option<ToolSource>,
    arguments: Option<Value>,
}

/// The token bounds of a conversation (section 6): the reviewer model's
/// window, net of its output reserve and a margin, and what its system
/// prompt takes of it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::runtime) struct Bounds {
    pub(in crate::runtime) window: usize,
    pub(in crate::runtime) system_tokens: usize,
}

/// The context window assumed for a model the catalog gives none.
pub(in crate::runtime) const UNKNOWN_CONTEXT_TOKENS: usize = 128_000;
/// The output reserve of a reviewer whose agent sets no output cap.
pub(in crate::runtime) const DEFAULT_OUTPUT_RESERVE: usize = 4_000;
/// Tokens kept free beyond the output reserve.
pub(in crate::runtime) const WINDOW_MARGIN: usize = 2_000;
/// Verdicts a new epoch carries forward as trajectory entries.
pub(in crate::runtime) const CARRIED_VERDICTS: usize = 5;
/// User messages a budgeted context always keeps from the start: the task.
const KEPT_FIRST_MESSAGES: usize = 3;

impl Bounds {
    /// The bounds of a reviewer model with `context` tokens (unknown:
    /// [`UNKNOWN_CONTEXT_TOKENS`]), at most `cap` (`[approval]
    /// max_context_tokens`), and an output cap of `output` (none:
    /// [`DEFAULT_OUTPUT_RESERVE`]), whose system prompt is `system`.
    pub(in crate::runtime) fn new(
        context: Option<u64>,
        cap: Option<u64>,
        output: Option<u64>,
        system: &str,
    ) -> Self {
        let context = context.map_or(UNKNOWN_CONTEXT_TOKENS, |context| {
            usize::try_from(context).unwrap_or(usize::MAX)
        });
        let context = cap.map_or(context, |cap| {
            context.min(usize::try_from(cap).unwrap_or(usize::MAX))
        });
        let output = output.map_or(DEFAULT_OUTPUT_RESERVE, |output| {
            usize::try_from(output).unwrap_or(usize::MAX)
        });
        Self {
            window: context.saturating_sub(output).saturating_sub(WINDOW_MARGIN),
            system_tokens: estimate_tokens(system),
        }
    }

    /// The user messages' share of the window: 30%.
    pub(in crate::runtime) fn messages(self) -> usize {
        self.window / 10 * 3
    }

    /// The trajectory's share of the window: 50%.
    fn trajectory(self) -> usize {
        self.window / 2
    }
}

/// How the request block names what arrived since the previous review.
#[derive(Clone, Copy)]
enum Since {
    FirstReview,
    StartedOver,
    Delta(usize),
}

/// The label of the parent agent's word to a subagent: its delegation
/// instructions and the messages it sends later. It carries the user's
/// authority (the user, 2026-12-07).
const PARENT_LABEL: &str = "[instructions from the parent agent]";

/// Whether a rendered message carries the user's authority.
fn has_authority(text: &str) -> bool {
    text.starts_with("[user] ")
        || text.starts_with("[scheduled prompt ")
        || text
            .strip_prefix(PARENT_LABEL)
            .is_some_and(|rest| rest.starts_with(' '))
}

/// Where each attachment of the log runs: its runtime, its kind, and its
/// workspace, by attachment name.
type Attachments = HashMap<String, (String, String, Option<String>)>;

/// The request block of `request` (section 4.6), the call `call` the log
/// recorded, saying what arrived since the previous review.
fn request_block(
    request: Option<&ApprovalRequest>,
    call: Option<&CallFacts>,
    attachments: &Attachments,
    since: Since,
) -> String {
    let mut text = String::from(REQUEST_OPEN);
    match since {
        Since::FirstReview => text.push_str("Messages since the previous review: none, this is the first review.\n"),
        Since::StartedOver => text.push_str(
            "Messages since the previous review: this conversation started over, so the context above is the session so far, within its budgets.\n",
        ),
        Since::Delta(0) => text.push_str("Messages since the previous review: none.\n"),
        Since::Delta(1) => text.push_str(
            "Messages since the previous review: 1, the last message entry in the context delta above.\n",
        ),
        Since::Delta(count) => {
            let _ = writeln!(
                text,
                "Messages since the previous review: {count}, the last {count} message entries in the context delta above."
            );
        }
    }
    let Some(request) = request else {
        text.push_str(REQUEST_CLOSE);
        return text;
    };
    if request
        .operation()
        .capabilities()
        .iter()
        .any(|capability| capability.action == PermissionAction::MEMORY_WRITE)
    {
        text.push_str(MEMORY_RUBRIC_OPEN);
        text.push_str(crate::memory_tools::PART_B);
        text.push_str(MEMORY_RUBRIC_CLOSE);
    }
    text.push_str(REQUEST_CALL_INTRO);
    text.push_str(&escape_untrusted(&request_call_json(
        request,
        call,
        attachments,
    )));
    text.push('\n');
    text.push_str(REQUEST_CONTRACT);
    text.push_str(REQUEST_CLOSE);
    text
}

/// The call under review as one JSON line: its name, where it runs, what
/// the permission rules saw, and its arguments, each from the log.
fn request_call_json(
    request: &ApprovalRequest,
    call: Option<&CallFacts>,
    attachments: &Attachments,
) -> String {
    let name = call
        .and_then(|call| call.name.clone())
        .or_else(|| {
            request
                .operation()
                .capabilities()
                .first()
                .map(|capability| capability.action.as_str().to_owned())
        })
        .unwrap_or_default();
    let executes_in = call.and_then(|call| call.source.as_ref()).map_or_else(
        || {
            request.runtime_id().map_or_else(
                || "unknown".to_owned(),
                |runtime| format!("the `{}` runtime", runtime.as_str()),
            )
        },
        |source| describe_source(attachments, source),
    );
    let permission = request
        .evaluations()
        .iter()
        .map(|evaluation| {
            serde_json::json!({
                "action": evaluation.trace.action.as_str(),
                "resource": evaluation.trace.normalized_resource,
            })
        })
        .collect::<Vec<_>>();
    let arguments = call
        .and_then(|call| call.arguments.as_ref())
        .map_or(Value::Null, |arguments| {
            cap_request_strings(&name, &canonical_json(arguments))
        });
    format!(
        "{{\"name\":{},\"executes_in\":{},\"permission\":{},\"arguments\":{}}}",
        serde_json::to_string(&name).expect("a string serializes"),
        serde_json::to_string(&executes_in).expect("a string serializes"),
        serde_json::to_string(&permission).expect("JSON serializes"),
        serde_json::to_string(&arguments).expect("JSON serializes"),
    )
}

/// The arguments of a call under review with a long `write` content or
/// `edit` string kept to its head and tail.
fn cap_request_strings(name: &str, arguments: &Value) -> Value {
    let keys: &[&str] = match name {
        "write" => &["content"],
        "edit" => &["old_string", "new_string", "oldString", "newString"],
        _ => return arguments.clone(),
    };
    let mut arguments = arguments.clone();
    if let Value::Object(object) = &mut arguments {
        for key in keys {
            if let Some(Value::String(text)) = object.get_mut(*key)
                && let Cow::Owned(capped) = cap_tokens(text, REQUEST_STRING_TOKEN_CAP)
            {
                *text = format!(
                    "{capped}\n[this {key} was cut for review; judge the call with more caution]"
                );
            }
        }
    }
    arguments
}

/// Where a tool of `source` runs: the runtime, its kind, and the workspace
/// its attachment recorded.
fn describe_source(attachments: &Attachments, source: &ToolSource) -> String {
    match source {
        ToolSource::Base => "the daemon's base layer (no workspace)".to_owned(),
        ToolSource::Runtime {
            runtime_id,
            attachment,
            ..
        } => match attachments.get(attachment.as_str()) {
            Some((_, kind, Some(workspace))) => format!(
                "the `{}` {kind} runtime with workspace {workspace}",
                runtime_id.as_str()
            ),
            Some((_, kind, None)) => {
                format!(
                    "the `{}` {kind} runtime (no workspace)",
                    runtime_id.as_str()
                )
            }
            None => format!("the `{}` runtime", runtime_id.as_str()),
        },
        ToolSource::Plugin { plugin } => format!("the plugin `{plugin}`"),
        ToolSource::Mcp { server, runtime_id } => match runtime_id {
            Some(runtime) => format!("the MCP server `{server}` on `{}`", runtime.as_str()),
            None => format!("the MCP server `{server}`"),
        },
        ToolSource::Acp { agent, runtime_id } => format!(
            "the ACP agent `{}` on `{}`",
            agent.as_str(),
            runtime_id.as_str()
        ),
    }
}

/// A short "on …" label for a trajectory entry.
fn source_label(source: Option<&ToolSource>) -> String {
    match source {
        Some(ToolSource::Base) => " on the base layer".to_owned(),
        Some(ToolSource::Runtime { runtime_id, .. }) => format!(" on {}", runtime_id.as_str()),
        Some(ToolSource::Plugin { plugin }) => format!(" from plugin {plugin}"),
        Some(ToolSource::Mcp { server, .. }) => format!(" on MCP server {server}"),
        Some(ToolSource::Acp { agent, .. }) => format!(" of ACP agent {}", agent.as_str()),
        None => String::new(),
    }
}

/// The newest run's `AGENTS.md` texts before `cut`, cut to
/// [`AGENTS_MD_TOKEN_CAP`] and escaped.
fn agents_md_before(loaded: &[(u64, Option<RunId>, String)], cut: u64) -> Option<String> {
    let before = loaded
        .iter()
        .filter(|(seq, _, _)| *seq < cut)
        .collect::<Vec<_>>();
    let run = before.last()?.1;
    let text = before
        .iter()
        .filter(|(_, owner, _)| *owner == run)
        .map(|(_, _, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    Some(escape_untrusted(&cap_tokens(&text, AGENTS_MD_TOKEN_CAP)).into_owned())
}

/// How many records past the last one read [`root_opening`] reads on to the
/// next it needs, rather than seek to it.
const READ_ON: u64 = 1_000;

/// What a delegated session inherits of its root (section 4.3): the root's
/// messages up to `until`, rendered, less those that a turn with `budget` for
/// messages leaves out, and the `AGENTS.md` texts of the newest run that
/// loaded any. It reads the records the log's state places
/// ([`MessageIndex`](crate::events::state::MessageIndex)), not the log.
pub(in crate::runtime) fn root_opening(
    log: &crate::events::EventLog,
    until: jiff::Timestamp,
    budget: usize,
) -> Result<Inherited, crate::events::EventLogError> {
    let state = log.state();
    let index = state.messages();
    let (messages, omitted) = index.opening(until, budget as u64);
    let needed = messages
        .iter()
        .flat_map(|message| [message.accepted_seq, Some(message.seq)])
        .flatten()
        .chain(index.agent_md().iter().copied())
        .collect::<BTreeSet<_>>();
    let mut records = HashMap::new();
    let mut pass = None;
    let mut last = 0;
    for seq in needed {
        let reading = match &mut pass {
            Some(reading) if seq - last <= READ_ON => reading,
            _ => pass.insert(log.history_range(seq..)?),
        };
        let found = reading.find(|event| event.as_ref().map_or(true, |event| event.seq >= seq));
        if let Some(event) = found.transpose()? {
            records.insert(event.seq, event);
        }
        last = seq;
    }
    let entries = messages.iter().filter_map(|message| {
        let accepted = message.accepted_seq.and_then(|seq| records.get(&seq));
        thread::indexed_message(message, accepted, records.get(&message.seq)?)
    });
    let agents_md = index.agent_md().iter().filter_map(|seq| {
        let event = records.get(seq)?;
        Some((event.seq, event.run_id, agents_md_text(event)?))
    });
    Ok(Inherited {
        entries: entries.collect(),
        omitted,
        agents_md: agents_md_before(&agents_md.collect::<Vec<_>>(), u64::MAX),
    })
}

fn agents_md_text(event: &StoredEvent) -> Option<String> {
    let Event::AgentMdLoaded { entries, .. } = &event.payload else {
        return None;
    };
    Some(
        entries
            .iter()
            .map(|entry| format!("{}:\n{}", entry.source.as_str(), entry.content))
            .collect::<Vec<_>>()
            .join("\n\n"),
    )
}

/// The instructions a delegated session got from its parent in `event`: the
/// first of them is what a descendant inherits of it (section 4.3).
pub(in crate::runtime) fn delegation_prompt(event: &StoredEvent) -> Option<String> {
    match &event.payload {
        Event::UserInputSubmitted { content, .. }
            if event
                .origin
                .as_ref()
                .is_some_and(|origin| origin.as_str() == DELEGATION_ORIGIN) =>
        {
            Some(format!(
                "{PARENT_LABEL} {}\n{}",
                timestamp_label(event.timestamp),
                escape_untrusted(&cap_tokens(&content.as_plain_text(), MESSAGE_TOKEN_CAP))
            ))
        }
        _ => None,
    }
}

fn timestamp_label(timestamp: jiff::Timestamp) -> String {
    timestamp.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// The label of a user input by its envelope origin (section 4.2). A
/// person in a client is `[user]`; scheduled prompts and agents' messages
/// arrive as producer messages instead ([`producer_label`]).
fn input_label(origin: Option<&str>) -> String {
    match origin {
        Some(origin) if origin == "user" || origin.starts_with("client:") => "[user]".to_owned(),
        Some(DELEGATION_ORIGIN) => PARENT_LABEL.to_owned(),
        Some(origin) => format!("[{origin}]"),
        None => "[input of unknown origin]".to_owned(),
    }
}

/// The label of a producer message the agent received, or `None` for one
/// the conversation leaves out: a background tool's or a delegation's
/// result is output, and a goal reminder is the engine's. A message from
/// `parent`, the reviewed session's parent, is the parent's instructions.
fn producer_label(owner: &ProducerOwner, parent: Option<SessionId>) -> Option<String> {
    if let Some(child) = owner.subagent_report_child() {
        return Some(format!("[report from subagent {child}]"));
    }
    match owner {
        ProducerOwner::External { source, name } => {
            Some(match (source.cron_job(), source.webhook_id()) {
                (Some(job), _) => format!("[scheduled prompt {job}]"),
                (None, Some(webhook)) => format!("[webhook event {webhook}]"),
                (None, None) => format!("[message from {} {}]", source.as_str(), name.as_str()),
            })
        }
        ProducerOwner::Agent { session_id } if parent == Some(*session_id) => {
            Some(PARENT_LABEL.to_owned())
        }
        ProducerOwner::Agent { session_id } => Some(format!("[message from agent {session_id}]")),
        // Why the agent's own work started: never the user's word.
        ProducerOwner::AcpAgent { agent, .. } => Some(format!("[{agent} started work on its own]")),
        // A kind of owner from a newer build: never the user's word.
        ProducerOwner::Unknown => Some("[message from an unknown producer]".to_owned()),
        ProducerOwner::Delegation { .. }
        | ProducerOwner::Goal { .. }
        | ProducerOwner::GoalControl { .. }
        | ProducerOwner::Restart {}
        | ProducerOwner::Tool { .. } => None,
        // A report, answered above.
        ProducerOwner::Subagent { .. } => None,
    }
}

/// The outcome a trajectory entry names for `termination`: `denied` when the
/// call failed as a tool denial, whatever its recorded outcome.
fn termination_outcome(termination: &cookie_agent_protocol::ToolCallTermination) -> &'static str {
    let denied = termination.error.as_ref().is_some_and(|error| {
        serde_json::from_str::<Value>(error.message.as_str())
            .ok()
            .and_then(|value| value.get("kind").and_then(Value::as_str).map(str::to_owned))
            .is_some_and(|kind| kind == "tool_denied")
    });
    match termination.outcome {
        _ if denied => "denied",
        ToolTerminationOutcome::Completed => "completed",
        ToolTerminationOutcome::Failed => "failed",
        ToolTerminationOutcome::Cancelled | ToolTerminationOutcome::Interrupted => "cancelled",
    }
}

/// A call that ended `outcome` as a trajectory entry, or `None` for a
/// read-only one (section 4.4).
fn trajectory_text(call: &CallFacts, outcome: &str) -> Option<String> {
    let name = call.name.as_deref().unwrap_or("unknown");
    if READ_ONLY_TOOLS.contains(&name) {
        return None;
    }
    let summary = call
        .arguments
        .as_ref()
        .map(|arguments| summarize_arguments(name, arguments))
        .unwrap_or_default();
    let mut text = format!(
        "[tool call] {name}{}: {outcome}",
        source_label(call.source.as_ref())
    );
    if !summary.is_empty() {
        text.push('\n');
        text.push_str(&summary);
    }
    Some(escape_untrusted(&cap_tokens(&text, TRAJECTORY_TOKEN_CAP)).into_owned())
}

/// A call's arguments as a trajectory entry keeps them (section 4.4): an
/// MCP tool's, like any other tool's, are its canonical argument object,
/// which the entry's cap cuts.
/// `filePath`, `oldString`, and `newString` are the names `read`, `write`,
/// and `edit` took before 2026-11, which a runtime not yet updated still
/// publishes.
fn summarize_arguments(name: &str, arguments: &Value) -> String {
    let string = |key: &str| arguments.get(key).and_then(Value::as_str);
    let path = || {
        string("path")
            .or_else(|| string("filePath"))
            .unwrap_or("?")
            .to_owned()
    };
    match name {
        "bash" if string("command").is_some() => {
            format!("command: {}", string("command").unwrap_or_default())
        }
        "write" => {
            let content = string("content").unwrap_or_default();
            format!(
                "path: {} ({} bytes)\n{}",
                path(),
                content.len(),
                first_lines(content, WRITE_LINES)
            )
        }
        "edit" => format!(
            "path: {}\nold:\n{}\nnew:\n{}",
            path(),
            first_lines(
                string("old_string")
                    .or_else(|| string("oldString"))
                    .unwrap_or_default(),
                EDIT_LINES
            ),
            first_lines(
                string("new_string")
                    .or_else(|| string("newString"))
                    .unwrap_or_default(),
                EDIT_LINES
            )
        ),
        _ => canonical_json(arguments).to_string(),
    }
}

#[cfg(test)]
pub(in crate::runtime) mod tests;
