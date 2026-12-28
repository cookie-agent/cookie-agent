//! The client state every Cookie Agent client shares: disposable projections
//! reduced from the protocol's stored and transient events, independent of
//! how a client renders them. The TUI and the web client both keep a
//! [`StateStore`]; it builds for `wasm32-unknown-unknown` too.
//!
//! Assistant attribution is derived only from the frozen `RunStarted` plus
//! `ModelAttemptStarted`/`ModelTurnCommitted` ownership — never from the
//! current picker, live agent files, or provider configuration. The visible
//! assistant header projects the canonical `Agent • Model[variant]`, with the
//! model's display name (looked up at render time) ahead of its id.

pub mod acp;
pub mod activity;
pub mod address;
pub mod agent_documents;
pub mod assets;
pub mod badges;
pub mod cache;
pub mod call_machines;
pub mod config;
pub mod config_form;
pub mod cron;
pub mod cut_points;
pub mod daemon_status;
pub mod effort;
pub mod elicitation;
pub mod exposure;
pub mod files;
pub mod format;
pub mod forward;
pub mod held;
pub mod history;
pub mod job_model;
pub mod markdown;
pub mod mcp;
pub mod memory;
pub mod model_draft;
pub mod model_input;
pub mod model_menu;
mod model_names;
pub mod offline_cache;
pub mod onboarding;
pub mod outbox;
pub mod ownership;
pub mod paths;
pub mod permission_modes;
pub mod permissions;
pub mod pins;
pub mod plugins;
pub mod presence;
pub mod projects;
pub mod providers;
pub mod queue_box;
mod reduce;
pub mod refresh;
pub mod reply;
pub mod restart;
pub mod rows;
pub mod run_watch;
mod runtime;
pub mod runtimes;
pub mod send;
pub mod session_actions;
pub mod session_delete;
pub mod session_filter;
pub mod session_rename;
pub mod session_schedules;
pub mod session_window;
pub mod shares;
pub mod skills;
pub mod speech;
pub mod subagents;
pub mod subscriptions;
pub mod tool_header;
pub mod transcript_mode;
pub mod tree;
pub mod unread;
pub mod uploads;
pub mod usage;
pub mod webhook;
pub mod webhook_view;

pub use reduce::approval_state_from_record;
use reduce::*;

pub use model_names::{ModelDisplayNames, document_id, variant_label};
pub use runtime::{
    EMPTY_RUNTIME_GUIDANCE, RuntimePhase, RuntimeState, catalog_refresh_status, default_agent_id,
};

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    time::Duration,
};

use web_time::Instant;

use cookie_agent_protocol::{
    AgentId, ApprovalCapability, ApprovalConstraints, ApprovalEvaluation, ApprovalFinalOutcome,
    ApprovalId, ApprovalRecord, ApprovalRequest, ApprovalStatus, ApprovalTrigger,
    AssistantToolCallRef, AttemptId, EventPayload, EventSubscriptionMessage, GoalId,
    GoalReminderIdentity, GoalState, GoalStatus, ModelErrorSummary, OperationFingerprint,
    PersistedModelTurn, PreparedApprovalResource, PreparedCapabilityLifetime, ProducerDeliveryMode,
    ProducerIdempotencyKey, ProducerMessageId, ProducerOwner, ReplayDecision, ReplayDisposition,
    ResolvedModelRef, RunId, RunSelection, SafeCode, SessionId, SessionMeta, SessionMetaSettings,
    SessionTitleChange, Sha256Digest, StoredEvent, StreamedOutputKind, ToolCallId,
    ToolTerminationOutcome, TransientEvent, Usage, VariantId,
};

use cookie_agent_protocol_transport::ClientDelivery;

use crate::markdown::MarkdownDocument;

/// The visible state of a tool invocation, reduced from the exact protocol-10
/// termination outcome. Failed, cancelled, and interrupted stay distinct.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ToolStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

/// What is producing an in-progress compaction.
#[derive(Clone, Debug, PartialEq)]
pub enum CompactingSource {
    /// The compaction agent, with the summary streamed so far (live-only).
    Summary {
        invocation_id: cookie_agent_protocol::InternalAgentInvocationId,
        text: String,
    },
    /// A provider-native compaction call; `model` is its rendered model.
    Native { model: String },
    /// A compaction of the session's ACP agent's own, by the agent's ID for
    /// it (client protocol 1.41.0).
    Agent { compaction_id: String },
}

/// A provider-native compaction call beside a compaction's summary, as its
/// live events told it (`native_compaction_started` / `_finished`).
#[derive(Clone, Debug, PartialEq)]
pub struct NativeCompactionCall {
    /// The model the call compacts for; its provider names the window.
    pub model: cookie_agent_protocol::ResolvedModelRef,
    /// Whether the call ended. Its end does not say how: a window that
    /// is missing from the checkpoint says it failed.
    pub finished: bool,
}

/// A tool invocation displayed inside its owning assistant item. The compact
/// title uses only the persisted `ToolPresentation`; its argument blocks, or
/// the raw arguments when it has none, appear only in the expanded detail.
/// The persisted display argument is byte-capped but may still carry control
/// characters, so render sites flatten it.
#[derive(Clone, Debug)]
pub struct ToolCallState {
    pub id: ToolCallId,
    pub owner: AssistantToolCallRef,
    pub presentation: cookie_agent_protocol::ToolPresentation,
    /// Durable tool input from the owning committed turn, shown expanded
    /// when the presentation has no argument blocks.
    pub arguments: String,
    pub status: ToolStatus,
    /// The result's display once the call ended. While it runs, the call
    /// shows `live_display` instead.
    pub display: Vec<cookie_agent_protocol::Open<cookie_agent_protocol::DisplayBlock>>,
    /// Why a call that did not complete ended, shown above its display.
    pub failure: Option<String>,
    /// The running call's latest progress message.
    pub progress: Option<String>,
    /// The running call's live display, which its progress changes.
    pub live_display: cookie_agent_protocol::LiveDisplay,
    /// The complete content of cut display blocks, loaded on request.
    pub full: Vec<FullContent>,
    /// The display view cut the call's result (client protocol 1.59.0):
    /// what it shows is the result's first bytes until it is read whole.
    pub cut: Option<history::CutResult>,
    /// The call's tool supports the background, so a running call can be
    /// moved there.
    pub backgroundable: bool,
    /// The call moved to the background; its result arrives later.
    pub backgrounded: bool,
    /// Changes with every mutation of this call, unique across sessions and
    /// rebuilds (see `next_tool_revision`), so its rendered row can be
    /// cached by it.
    pub revision: u64,
}

/// The complete content behind a cut display block (its `full` artifact),
/// read with `artifact.read` when the user asks for it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FullContent {
    /// The block's index in the call's display.
    pub block: usize,
    pub state: FullContentState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FullContentState {
    Loading,
    /// The first [`MAX_FULL_CONTENT_BYTES`] of the artifact as text, and
    /// whether the artifact is longer.
    Loaded {
        text: String,
        truncated: bool,
    },
    Failed(String),
}

/// The most of a cut block's complete content the TUI reads and keeps: one
/// `artifact.read` chunk.
pub const MAX_FULL_CONTENT_BYTES: u64 = cookie_agent_protocol::ARTIFACT_CHUNK_BYTES;

/// Applies one live progress update to a running call, as a
/// `tool_call_progress` transient does.
#[cfg(any(test, feature = "test-support"))]
pub fn reduce_live_progress_for_test(
    state: &mut SessionState,
    tool_call_id: ToolCallId,
    message: &str,
    delta: cookie_agent_protocol::DisplayDelta,
) {
    reduce_transient(
        state,
        jiff::Timestamp::now(),
        EventPayload::ToolCallProgress {
            tool_call_id,
            message: cookie_agent_protocol::SafeDisplayText::new(message).expect("message"),
            display: Some(delta.into()),
        },
    );
}

/// A fresh tool revision: process-wide, so a projection rebuilt from history
/// never reuses one a cached row was keyed by.
pub(crate) fn next_tool_revision() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl ToolCallState {
    /// Whether `other` shows what this call shows: every field but the
    /// revision. A fold of held history keeps a call's revision when it
    /// does, so its row is not drawn again.
    #[must_use]
    pub fn shows_as(&self, other: &Self) -> bool {
        let Self {
            id,
            owner,
            presentation,
            arguments,
            status,
            display,
            failure,
            progress,
            live_display,
            full,
            cut,
            backgroundable,
            backgrounded,
            revision: _,
        } = self;
        *id == other.id
            && *owner == other.owner
            && *presentation == other.presentation
            && *arguments == other.arguments
            && *status == other.status
            && *display == other.display
            && *failure == other.failure
            && *progress == other.progress
            && *live_display == other.live_display
            && *full == other.full
            && *cut == other.cut
            && *backgroundable == other.backgroundable
            && *backgrounded == other.backgrounded
    }

    /// A call that just started, with nothing shown yet.
    pub fn started(
        id: ToolCallId,
        owner: AssistantToolCallRef,
        presentation: cookie_agent_protocol::ToolPresentation,
        arguments: String,
    ) -> Self {
        Self {
            id,
            owner,
            presentation,
            arguments,
            status: ToolStatus::Running,
            display: Vec::new(),
            failure: None,
            progress: None,
            live_display: Default::default(),
            full: Vec::new(),
            cut: None,
            backgroundable: false,
            backgrounded: false,
            revision: next_tool_revision(),
        }
    }

    /// The exact compact title: the persisted sanitized tool title plus its
    /// persisted display argument, never reparsed from raw input. The argument is
    /// byte-capped but not flattened, so a render site must sanitize it and
    /// abbreviate it to its own budget.
    pub fn compact_title(&self) -> String {
        match &self.presentation.primary_argument {
            Some(argument) => format!("{} {argument}", self.presentation.title),
            None => self.presentation.title.to_string(),
        }
    }

    /// The blocks the call shows now: the live display while it runs, then
    /// its result's.
    pub fn shown_display(
        &self,
    ) -> &[cookie_agent_protocol::Open<cookie_agent_protocol::DisplayBlock>] {
        if self.status == ToolStatus::Running {
            self.live_display.blocks()
        } else {
            &self.display
        }
    }

    /// The loaded complete content of display block `block`, if any.
    pub fn full_content(&self, block: usize) -> Option<&FullContentState> {
        self.full
            .iter()
            .find(|full| full.block == block)
            .map(|full| &full.state)
    }

    /// The failure and the shown display as text, for tests.
    #[cfg(any(test, feature = "test-support"))]
    pub fn shown_text(&self) -> String {
        let display = cookie_agent_protocol::display_text(self.shown_display());
        match &self.failure {
            Some(failure) if display.is_empty() => failure.clone(),
            Some(failure) => format!("{failure}\n{display}"),
            None => display,
        }
    }
}

/// One durable approval request projected for internal evaluation and, only
/// after escalation, possible user interaction.
#[derive(Clone, Debug)]
pub struct ApprovalState {
    pub session_id: SessionId,
    pub approval_id: ApprovalId,
    pub request_revision: u64,
    /// The tool call the approval gates.
    pub tool_call_id: ToolCallId,
    pub operation_fingerprint: OperationFingerprint,
    pub trigger: ApprovalTrigger,
    pub normalized_arguments_digest: Sha256Digest,
    pub execution_context_digest: Sha256Digest,
    pub capability_lifetime: PreparedCapabilityLifetime,
    pub capabilities: Vec<ApprovalCapability>,
    pub resources: Vec<PreparedApprovalResource>,
    pub evaluations: Vec<ApprovalEvaluation>,
    pub constraints: ApprovalConstraints,
    pub escalated: bool,
    /// What the approval reviewer made of the call, once it was evaluated.
    pub reviewer: Option<ReviewerNote>,
    /// When the request was recorded: the durable timestamp of its
    /// `approval_requested` event. `None` for an approval from a listing.
    pub requested_at: Option<jiff::Timestamp>,
    /// For an ACP agent's permission request, its harness's options in
    /// its order: the buttons the user answers with.
    pub agent_options: Vec<cookie_agent_protocol::ApprovalAgentOption>,
    /// Why its harness asks, in its words, when it said.
    pub agent_reason: Option<String>,
}

/// The approval reviewer's part in an approval, as clients show it
/// (approval reviewer spec section 7).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReviewerNote {
    /// The reviewer answered, with its one-sentence reason when it gave one.
    Decided { reason: Option<String> },
    /// The reviewer failed, so the call is the user's to decide.
    Failed,
}

/// What the approval reviewer decided about a call, and how long it took
/// (UX review #14).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ToolReview {
    /// How long from the request to the reviewer's decision, when the
    /// request's time is known.
    pub took: Option<std::time::Duration>,
    pub verdict: ReviewVerdict,
}

/// The approval reviewer's verdict on a call.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ReviewVerdict {
    /// It let the call run.
    Allowed,
    /// It refused the call.
    Denied,
    /// It handed the call to the user.
    Asked,
    /// It failed, so the call went to the user.
    Failed,
}

impl ToolReview {
    /// The review the reviewer's `decision` at `at` makes of a request made
    /// at `requested_at`; `None` when no reviewer made it.
    #[must_use]
    pub fn of(
        decision: &cookie_agent_protocol::ApprovalInternalDecision,
        requested_at: Option<jiff::Timestamp>,
        at: jiff::Timestamp,
    ) -> Option<Self> {
        use cookie_agent_protocol::ApprovalInternalDecisionKind as Kind;
        let verdict = match ReviewerNote::of(decision)? {
            ReviewerNote::Failed => ReviewVerdict::Failed,
            ReviewerNote::Decided { .. } => match decision.decision {
                Kind::Allow => ReviewVerdict::Allowed,
                Kind::Deny => ReviewVerdict::Denied,
                Kind::Escalate | Kind::Ask => ReviewVerdict::Asked,
            },
        };
        let took = requested_at.map(|since| {
            std::time::Duration::try_from(at.duration_since(since)).unwrap_or_default()
        });
        Some(Self { took, verdict })
    }
}

impl ReviewerNote {
    /// The note of an internal decision, or `None` when no reviewer made it.
    #[must_use]
    pub fn of(decision: &cookie_agent_protocol::ApprovalInternalDecision) -> Option<Self> {
        if decision.source != cookie_agent_protocol::ApprovalDecisionSource::InternalAgent {
            return None;
        }
        if decision.reason_code == cookie_agent_protocol::ApprovalReasonCode::InternalAgentFailed {
            return Some(Self::Failed);
        }
        Some(Self::Decided {
            reason: decision.rationale.clone(),
        })
    }

    /// The line an escalated call's approval shows: "The reviewer asks:
    /// `<reason>`", or that it failed. `None` when the reviewer gave no reason.
    #[must_use]
    pub fn escalation_line(&self) -> Option<String> {
        match self {
            Self::Decided {
                reason: Some(reason),
            } => Some(format!("The reviewer asks: {reason}")),
            Self::Decided { reason: None } => None,
            Self::Failed => Some("The reviewer failed, so the call is yours to decide.".into()),
        }
    }
}

impl ApprovalState {
    /// What `resource`, one of [`Self::resources`], names, as its evaluation
    /// reads it: a command, a path, an address.
    #[must_use]
    pub fn resource_text<'a>(&'a self, resource: &'a PreparedApprovalResource) -> &'a str {
        self.evaluations
            .iter()
            .find(|evaluation| evaluation.resource_digest == resource.binding_digest)
            .map_or(resource.canonical.as_str(), |evaluation| {
                evaluation.trace.normalized_resource.as_str()
            })
    }

    /// Whether the approval reviewer is still deciding: the request is
    /// neither escalated to the user nor evaluated yet.
    pub fn is_under_review(&self) -> bool {
        !self.escalated && self.reviewer.is_none()
    }

    /// User-visible/respondable approvals must have a durable escalation and
    /// must still be within their response lifetime.
    pub fn is_visible_user_escalation(&self) -> bool {
        self.escalated
            && self
                .constraints
                .expires_at
                .is_none_or(|expires_at| expires_at > jiff::Timestamp::now())
    }
}

/// Leveled diagnostic severity for TUI-only event rows. This is a display
/// projection classification; durable protocol events are unchanged.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum EventLevel {
    Debug,
    Info,
    Warning,
    Error,
}

impl EventLevel {
    /// The lowest level a client shows unless the user picks another: the
    /// TUI's `minimum_event_level` default, and the web client's `/events`.
    pub const DEFAULT_MINIMUM: Self = Self::Warning;

    pub fn badge(self) -> &'static str {
        match self {
            Self::Debug => "[D]",
            Self::Info => "[I]",
            Self::Warning => "[W]",
            Self::Error => "[E]",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

/// Frozen producing identity for one assistant attempt/turn, reduced from the
/// exact protocol-10 attempt and turn ownership events.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrozenAssistantAttribution {
    pub agent: AgentId,
    pub resolved_model: ResolvedModelRef,
    /// An ACP agent's own model and effort as the attempt started
    /// ([`acp::model_label`], `Opus • High`), in place of its synthetic
    /// `acp/<agent>` model; `None` for a model run, or an agent that names
    /// no model option.
    pub acp_model: Option<String>,
}

impl FrozenAssistantAttribution {
    /// The visible header `<agent-id> • <Model Name> • <variant>`. The display
    /// name is a render-time lookup; without a distinct name the header shows
    /// `<provider>/<model-id>` instead. Exact base behavior shows no variant.
    /// An ACP agent shows its own model and effort.
    pub fn header(&self, names: &ModelDisplayNames) -> String {
        match &self.acp_model {
            Some(label) => format!("{} • {label}", self.agent),
            None => format!(
                "{} • {}",
                self.agent,
                names.selection_label(&self.resolved_model.selection)
            ),
        }
    }

    /// The variant retained in structured attribution, rendered as `base`
    /// when the frozen selection is exact base behavior.
    pub fn variant_label(&self) -> String {
        variant_label(&self.resolved_model.selection)
    }
}

/// A file part as one line: `📎 name · type · size`.
pub fn attachment_chip(artifact: &cookie_agent_protocol::ArtifactRef) -> String {
    format!(
        "📎 {} · {} · {}",
        artifact.display_name(),
        artifact.media_type,
        cookie_agent_protocol::human_bytes(artifact.byte_length)
    )
}

/// A media type as a short word for people: `JPEG image`, `PDF`,
/// `MP4 video`, `ZIP archive`. A `kind: file` upload's
/// `application/octet-stream` is `file`, as is a type with no short name;
/// another type is its subtype in capitals (`CSV`).
#[must_use]
pub fn media_type_word(media_type: &str) -> String {
    let media_type = media_type
        .split(';')
        .next()
        .unwrap_or(media_type)
        .trim()
        .to_ascii_lowercase();
    let (kind, subtype) = media_type.split_once('/').unwrap_or(("", ""));
    if matches!(kind, "image" | "video" | "audio") {
        let named = match subtype {
            "jpeg" | "pjpeg" => Some("JPEG"),
            "png" | "apng" => Some("PNG"),
            "gif" => Some("GIF"),
            "webp" => Some("WebP"),
            "svg+xml" => Some("SVG"),
            "heic" | "heif" => Some("HEIC"),
            "avif" => Some("AVIF"),
            "mp4" if kind == "audio" => Some("M4A"),
            "mp4" => Some("MP4"),
            "webm" => Some("WebM"),
            "quicktime" => Some("QuickTime"),
            "mpeg" if kind == "audio" => Some("MP3"),
            "mpeg" => Some("MPEG"),
            "wav" | "wave" | "x-wav" | "vnd.wave" => Some("WAV"),
            "ogg" => Some("OGG"),
            "flac" | "x-flac" => Some("FLAC"),
            "aac" => Some("AAC"),
            "opus" => Some("Opus"),
            _ => None,
        };
        return match named.map(str::to_owned).or_else(|| short_subtype(subtype)) {
            Some(name) => format!("{name} {kind}"),
            None => kind.to_owned(),
        };
    }
    let word = match (kind, subtype) {
        (_, "pdf") => "PDF",
        ("text", "plain") => "text",
        ("text", "markdown") => "Markdown",
        ("text", "html") => "HTML page",
        (_, "zip" | "x-zip-compressed") => "ZIP archive",
        (_, "gzip" | "x-gzip") => "gzip archive",
        (_, "x-tar") => "tar archive",
        (_, "json") => "JSON",
        (_, "octet-stream") => "file",
        _ => {
            return short_subtype(subtype)
                .unwrap_or_else(|| if kind == "text" { "text" } else { "file" }.to_owned());
        }
    };
    word.to_owned()
}

/// A subtype short and plain enough to show in capitals (`csv`, `x-yaml`),
/// else `None` (a vendor tree, or a long name).
fn short_subtype(subtype: &str) -> Option<String> {
    let subtype = subtype.split('+').next().unwrap_or(subtype);
    let subtype = subtype.strip_prefix("x-").unwrap_or(subtype);
    (!subtype.is_empty()
        && subtype.len() <= 8
        && subtype.chars().all(|char| char.is_ascii_alphanumeric()))
    .then(|| subtype.to_ascii_uppercase())
}

/// Whether a user's file was stored as a `kind: file` upload, which the
/// model sees by its name and size alone.
#[must_use]
pub fn stored_as_file(artifact: &cookie_agent_protocol::ArtifactRef) -> bool {
    artifact.media_type == cookie_agent_protocol::FILE_UPLOAD_MEDIA_TYPE
}

/// What clients tell a person about a user's file stored as a file
/// ([`stored_as_file`]).
pub const STORED_AS_FILE_NOTE: &str = "The model saw only this file's name and size";

/// The text a person reads for `content`: text parts as they are and each
/// file part as its [`attachment_chip`], one part per line. A part of a kind
/// this build does not know reads as its tag.
pub fn user_content_text(content: &cookie_agent_protocol::UserContent) -> String {
    use cookie_agent_protocol::{Open, UserContentPart};
    if let [Open::Known(UserContentPart::Text { text })] = content.parts() {
        return text.clone();
    }
    content
        .parts()
        .iter()
        .map(|part| match part {
            Open::Known(UserContentPart::Text { text }) => text.clone(),
            Open::Known(UserContentPart::File { artifact }) => attachment_chip(artifact),
            Open::Unknown { tag, .. } => format!("[unsupported content: {tag}]"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What of a user's input goes back into the composer for editing: its text
/// parts, joined by newlines, and its file parts as attachments.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct ComposerInput {
    pub text: String,
    pub files: Vec<cookie_agent_protocol::ArtifactRef>,
}

impl ComposerInput {
    /// Input of text alone.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            files: Vec::new(),
        }
    }

    /// The composer's share of `content`. A part of a kind this build does
    /// not know cannot be edited, so it is left out.
    pub fn of(content: &cookie_agent_protocol::UserContent) -> Self {
        Self {
            text: content.texts().collect::<Vec<_>>().join("\n"),
            files: content.files().cloned().collect(),
        }
    }

    /// The input as content to submit: its text, unless blank, then a file
    /// part for each attachment; `None` when there is neither.
    pub fn content(&self) -> Option<cookie_agent_protocol::UserContent> {
        use cookie_agent_protocol::{Open, UserContentPart};
        let text = (!self.text.trim().is_empty()).then(|| {
            Open::Known(UserContentPart::Text {
                text: self.text.clone(),
            })
        });
        let parts = text
            .into_iter()
            .chain(self.files.iter().map(|artifact| {
                Open::Known(UserContentPart::File {
                    artifact: artifact.clone(),
                })
            }))
            .collect();
        cookie_agent_protocol::UserContent::new(parts).ok()
    }
}

/// [`user_content_text`] as markdown without its files, which clients draw
/// from [`SessionState::user_files`]: text parts are markdown already, and
/// a part of a kind this build does not know reads as its escaped tag.
fn user_content_markdown(content: &cookie_agent_protocol::UserContent) -> String {
    use cookie_agent_protocol::{Open, UserContentPart};
    if let [Open::Known(UserContentPart::Text { text })] = content.parts() {
        return text.clone();
    }
    let escape = |text: String| {
        text.chars()
            .fold(String::with_capacity(text.len()), |mut out, character| {
                if character.is_ascii_punctuation() {
                    out.push('\\');
                }
                out.push(character);
                out
            })
    };
    content
        .parts()
        .iter()
        .filter_map(|part| match part {
            Open::Known(UserContentPart::Text { text }) => Some(text.clone()),
            Open::Known(UserContentPart::File { .. }) => None,
            Open::Unknown { tag, .. } => Some(escape(format!("[unsupported content: {tag}]"))),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One steered message the engine admitted into its pending-input lane but
/// has not yet promoted to the model-facing log. Pure event reduction: the
/// lane is exactly what `UserInputAdmitted`/`UserInputSubmitted` and the recall
/// events describe, so replays rebuild it identically.
#[derive(Clone, Debug)]
pub struct PendingInput {
    pub text: String,
    /// What a recall or a void hands back to the composer.
    pub composer: ComposerInput,
    pub admission_seq: u64,
    /// Durable admission timestamp from the admitting event.
    pub admitted_at: jiff::Timestamp,
    /// The client that admitted it; absent on records without an origin.
    pub origin: Option<cookie_agent_protocol::EventOrigin>,
}

/// Unsent input a run end (or a failed request) left without a destination.
/// The UI restores it into the composer of the client that wrote it.
#[derive(Clone, Debug)]
pub struct VoidedInput {
    /// The seq of the event that admitted or queued it; restores keep
    /// submission order.
    pub seq: u64,
    pub origin: Option<cookie_agent_protocol::EventOrigin>,
    /// This client's own input handed back by a failed request: restored
    /// whatever the origin.
    pub parked: bool,
    pub input: ComposerInput,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProducerMessageStatus {
    Pending,
    Admitted,
    Claimed,
    Consumed,
    Discarded,
}

/// One rendered conversation item.
#[derive(Clone, Debug)]
pub enum TranscriptItem {
    User {
        id: u64,
        version: u64,
        /// The submitted text, rendered as markdown with typed newlines kept.
        markdown: MarkdownDocument,
        /// Physical sequence of the `UserInputSubmitted` event that created
        /// the row: the revert/fork menu targets it with `through_seq`.
        seq: u64,
    },
    Assistant {
        id: u64,
        version: u64,
        attribution: FrozenAssistantAttribution,
        committed_turn_seq: Option<u64>,
        children: Vec<AssistantChild>,
        /// Durable time each child entered the block, parallel to
        /// `children`: streamed parts at their first delta, committed turn
        /// content at its commit, started tools at their start. Cross-session
        /// rows (aggregated descendant warnings and errors) splice between
        /// children by these times, so a run block that spans many turns
        /// does not push them below content that happened later. A length
        /// mismatch (hand-built items) means unknown.
        child_times: Vec<jiff::Timestamp>,
    },
    /// A leveled diagnostic row (lifecycle notices, model warnings,
    /// failures). Never user/assistant/tool content; filtering these rows by
    /// level cannot hide conversation content or approvals.
    Event {
        id: u64,
        version: u64,
        level: EventLevel,
        text: String,
        /// How many times this exact warning or error was pushed in the
        /// session; repeats fold into one row instead of stacking (see
        /// `push_event`).
        repeat: u32,
    },
    /// A context compaction still in progress. The summarizer's terminal
    /// event or the native call's end removes the row, and a committed
    /// checkpoint adds its own.
    Compacting {
        id: u64,
        version: u64,
        /// The summarizer's start sequence, or the durable sequence a native
        /// call followed.
        seq: u64,
        source: CompactingSource,
        /// The provider-native call beside the summary, when one started
        /// (live-only, so a replayed compaction has none).
        native: Option<NativeCompactionCall>,
        /// The context's size as it started: the latest turn's.
        tokens: Option<u64>,
    },
    /// A committed context checkpoint rendered inline at its durable event.
    Compaction {
        id: u64,
        version: u64,
        seq: u64,
        commit: Box<cookie_agent_protocol::ContextCheckpointCommit>,
        /// The provider of a native call that ran beside the summary and
        /// left no window in the checkpoint: the call failed. Known only
        /// to a client that saw the call live.
        failed_native: Option<cookie_agent_protocol::ProviderId>,
    },
    /// A compaction whose summary failed: nothing was committed, and the
    /// session goes on at its size. It stands where its row stood.
    CompactionFailed {
        id: u64,
        seq: u64,
        /// Why, as the diagnostic for the failure says it.
        reason: String,
        /// The context's size, which the compaction left as it was.
        tokens: Option<u64>,
    },
    /// A plugin-injected model message rendered inline at its durable event.
    PluginMessage {
        id: u64,
        version: u64,
        seq: u64,
        role: cookie_agent_protocol::ExtensionMessageRole,
        input: String,
    },
    /// AGENTS.md context loaded at a root run start, rendered inline when it
    /// differs from the previous run's (see `agent_md_previous_run`): every
    /// file of the run's `AGENTS.md` turn, and the turn as the model reads
    /// it. A later load of the same run updates the row.
    AgentMd {
        id: u64,
        version: u64,
        seq: u64,
        entries: Vec<cookie_agent_protocol::AgentMdEntry>,
        text: String,
    },
    /// Input the engine adds to the model's beyond the conversation, such
    /// as the memory snapshot turn: a collapsible row whose body is the
    /// text the model reads (see [`model_input`]).
    ModelInput {
        id: u64,
        version: u64,
        seq: u64,
        kind: model_input::ModelInputKind,
        header: String,
        text: String,
    },
    /// A skill body loaded into model context, rendered inline at its event.
    SkillLoaded {
        id: u64,
        version: u64,
        seq: u64,
        name: String,
        source_path: String,
        args: String,
        rendered_body: String,
    },
    /// A model's memory tool saved, edited, or deleted the memory at `url`
    /// (memory spec section 16.9.10), as a daemon before 2026-10-24
    /// recorded it: one line, such as `Saved project://cookie-agent/release`,
    /// that opens the Memory view at that memory. A change that follows
    /// the memory tool call that made it folds into that call's row
    /// instead, so only a change the reducer cannot match has a line. It
    /// is not a diagnostic, so no level filter hides it.
    MemoryChange {
        id: u64,
        seq: u64,
        change: cookie_agent_protocol::MemoryChangeKind,
        url: String,
    },
    /// A notice of a session's ACP agent (its `notice` update, or before
    /// client protocol 1.41.0 a compaction or a message between its
    /// sessions), shown where it arrived; no level filter
    /// hides it (client protocol 1.20.0).
    AcpNotice {
        id: u64,
        /// Bumped when the notice changes, as an agent's question's does
        /// once it is answered.
        version: u64,
        notice: cookie_agent_protocol::AcpNotice,
    },
    /// A compaction of the session's ACP agent's own, at its end, shown as
    /// the session's own compaction is (client protocol 1.41.0).
    AgentCompaction {
        id: u64,
        seq: u64,
        summary: Option<String>,
    },
    /// A message between the ACP agent's sessions, such as a subagent's task
    /// or its report, shown as a producer message is (client protocol
    /// 1.41.0).
    AgentSessionMessage {
        id: u64,
        seq: u64,
        message: cookie_agent_protocol::AcpSessionMessage,
    },
    /// A command of the ACP agent's that ran in the background ended,
    /// such as Claude Code's background shell, shown as a background
    /// call's report is (client protocol 1.50.0). `ended_at` is when the
    /// session recorded it.
    AgentBackgroundEnded {
        id: u64,
        seq: u64,
        ended_at: jiff::Timestamp,
        ended: cookie_agent_protocol::AcpBackgroundEnded,
    },
    /// An ACP agent's plan during one run: a checklist the agent replaces
    /// as it works, kept in place (`docs/site/specs/acp-agents.md`
    /// section 6). Each run's plan is its own row.
    Plan {
        id: u64,
        version: u64,
        run: Option<RunId>,
        entries: Vec<cookie_agent_protocol::PlanEntry>,
    },
    Goal {
        id: u64,
        seq: u64,
        /// Show the user’s `/goal` action. A tool-created goal is an agent
        /// update instead, not a user message.
        activation: bool,
        goal: GoalState,
    },
    ProducerMessage {
        id: u64,
        /// Acceptance sequence for queue ordering. The row itself moves to
        /// the effective admission boundary in the conversation.
        seq: u64,
        /// Durable timestamp of the accepting event, retained independently
        /// from the pruned generation-timing index for stable queue age.
        accepted_at: jiff::Timestamp,
        message_id: ProducerMessageId,
        producer_owner: ProducerOwner,
        mode: ProducerDeliveryMode,
        body: String,
        /// The producer's description, frozen at acceptance.
        summary: Option<String>,
        reminder: Option<GoalReminderIdentity>,
        status: ProducerMessageStatus,
    },
    /// History the display view has not loaded (client protocol 1.59.0):
    /// older history at the top of the transcript, or the middle of a run
    /// larger than the first answer. Reading it is
    /// [`StateStore::request_history`] with `before`.
    History {
        id: u64,
        /// Changes when the row's read starts or fails.
        version: u64,
        /// The sequence the history left out ends before.
        before: u64,
        /// How many display events a gap left out; `None` for older
        /// history, whose size is not known.
        skipped: Option<u64>,
        /// The older history a gap's row also stands for, when nothing a
        /// transcript shows lies between the two: that history's `before`.
        /// The reduced mode, whose closed fold hides the gap, shows it as
        /// its own row.
        older: Option<u64>,
        /// A read of it (the gap's or the older history's) is in flight.
        loading: bool,
        /// Why its last read failed.
        failed: Option<String>,
    },
}

/// One ordered child segment inside an assistant item, owned by the committed
/// turn/tool ownership events. There are no top-level reasoning or tool items.
#[derive(Clone, Debug)]
pub enum AssistantChild {
    Text {
        /// Sequence number of the first delta in this consecutive segment.
        id: u64,
        version: u64,
        markdown: MarkdownDocument,
    },
    Thinking {
        /// Sequence number of the first delta in this consecutive segment.
        id: u64,
        version: u64,
        text: String,
    },
    Tool {
        call_id: ToolCallId,
    },
    /// Inline producer change within one run-scoped assistant item.
    Attribution {
        resolved_model: ResolvedModelRef,
    },
    /// A durable tool placeholder from committed turn content, carrying the
    /// exact content index. A started tool replaces its placeholder through
    /// `owner.content_index`; an unstarted placeholder renders its committed
    /// call.
    CommittedTool {
        turn_seq: u64,
        content_index: u32,
        /// The committed call's tool name, so the placeholder can render a
        /// pending row instead of an error while execution has not started.
        name: SafeCode,
    },
    /// A durable assistant media part at its exact committed content index.
    MediaFile {
        turn_seq: u64,
        content_index: u32,
        file: cookie_agent_protocol::PersistedFilePart,
    },
    /// A UI-only annotation rendered inline inside the assistant block
    /// (e.g. `model interrupted` when the run was cancelled mid-attempt).
    Notice {
        text: String,
    },
}

impl AssistantChild {
    pub fn id(&self) -> u64 {
        match self {
            Self::Text { id, .. } | Self::Thinking { id, .. } => *id,
            Self::Tool { .. }
            | Self::Attribution { .. }
            | Self::CommittedTool { .. }
            | Self::MediaFile { .. }
            | Self::Notice { .. } => 0,
        }
    }

    pub fn version(&self) -> u64 {
        match self {
            Self::Text { version, .. } | Self::Thinking { version, .. } => *version,
            Self::Tool { .. }
            | Self::Attribution { .. }
            | Self::CommittedTool { .. }
            | Self::MediaFile { .. }
            | Self::Notice { .. } => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AssistantPartKind {
    Text,
    Thinking,
}

#[derive(Clone, Copy, Debug)]
pub struct OpenAssistantProjection {
    item_id: u64,
    part_id: u64,
    kind: AssistantPartKind,
    /// Durable timestamp of the event that opened this part. Sealing a
    /// thinking part derives its "thought for Ns" duration from event
    /// timestamps, so replays reproduce the original elapsed time.
    opened_at: jiff::Timestamp,
}

impl TranscriptItem {
    pub fn id(&self) -> u64 {
        match self {
            Self::User { id, .. }
            | Self::Assistant { id, .. }
            | Self::Event { id, .. }
            | Self::Compacting { id, .. }
            | Self::Compaction { id, .. }
            | Self::CompactionFailed { id, .. }
            | Self::PluginMessage { id, .. }
            | Self::AgentMd { id, .. }
            | Self::SkillLoaded { id, .. }
            | Self::ModelInput { id, .. }
            | Self::MemoryChange { id, .. }
            | Self::Goal { id, .. }
            | Self::Plan { id, .. }
            | Self::AcpNotice { id, .. }
            | Self::AgentCompaction { id, .. }
            | Self::AgentSessionMessage { id, .. }
            | Self::AgentBackgroundEnded { id, .. }
            | Self::ProducerMessage { id, .. }
            | Self::History { id, .. } => *id,
        }
    }

    pub fn version(&self) -> u64 {
        match self {
            Self::User { version, .. }
            | Self::Assistant { version, .. }
            | Self::Event { version, .. }
            | Self::Compacting { version, .. }
            | Self::Compaction { version, .. }
            | Self::PluginMessage { version, .. }
            | Self::AgentMd { version, .. }
            | Self::SkillLoaded { version, .. }
            | Self::ModelInput { version, .. }
            | Self::AcpNotice { version, .. }
            | Self::Plan { version, .. } => *version,
            Self::Goal { .. }
            | Self::MemoryChange { .. }
            | Self::AgentCompaction { .. }
            | Self::CompactionFailed { .. }
            | Self::AgentSessionMessage { .. }
            | Self::AgentBackgroundEnded { .. } => 0,
            Self::History { version, .. } => *version,
            Self::ProducerMessage { status, .. } => match status {
                ProducerMessageStatus::Pending => 0,
                ProducerMessageStatus::Admitted => 1,
                ProducerMessageStatus::Claimed => 2,
                ProducerMessageStatus::Consumed => 3,
                ProducerMessageStatus::Discarded => 4,
            },
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn user(text: impl Into<String>) -> Self {
        Self::User {
            id: 1,
            version: 0,
            markdown: MarkdownDocument::new(text.into()).finished(),
            // Layout fixtures never target the row; any plausible physical
            // sequence (SessionCreated owns 1) keeps the field inhabited.
            seq: 2,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn internal(text: impl Into<String>) -> Self {
        Self::Event {
            id: 1,
            version: 0,
            level: EventLevel::Info,
            text: text.into(),
            repeat: 1,
        }
    }
}

/// One live streaming attempt, owning one assistant item.
#[derive(Clone, Debug)]
pub struct AttemptProjection {
    item_id: u64,
    run_id: Option<RunId>,
    /// Retained independently of the currently open run segment so a later
    /// input boundary cannot make this attempt erase older committed children.
    committed_prefix: usize,
    attribution_marker: Option<usize>,
    /// Earlier blocks this attempt streamed into before interleaved event
    /// rows split them off, each with the committed prefix it keeps. The
    /// attempt's uncommitted output in those blocks is pruned when the
    /// attempt abandons or its turn commits (the committed turn rebuilds
    /// canonically in the newest block).
    split_segments: Vec<(u64, usize)>,
}

/// The assistant item accumulating attempts until the run's next input boundary.
#[derive(Clone, Debug)]
pub struct RunAssistantProjection {
    pub run_id: RunId,
    pub(crate) item_id: u64,
    pub committed_prefix: usize,
    pub current_model: ResolvedModelRef,
    /// An event row interleaved after this block while a turn was in flight.
    /// The part streaming at that moment finishes in this block, but the
    /// next new segment (a part of another kind, a tool call, or a new
    /// attempt) opens a fresh block after the row.
    pub(crate) split_pending: bool,
    /// The durable time of the row that made the split pending: when this
    /// block's work ended, should the split happen.
    pub(crate) split_at: Option<jiff::Timestamp>,
}

impl RunAssistantProjection {
    /// Marks the block split-pending at the durable time `at`, keeping the
    /// time of the first row when one is already pending.
    pub(crate) fn mark_split_pending(&mut self, at: jiff::Timestamp) {
        if !self.split_pending {
            self.split_at = Some(at);
        }
        self.split_pending = true;
    }

    /// The block keeps taking output: no split is pending.
    pub(crate) fn clear_split(&mut self) {
        self.split_pending = false;
        self.split_at = None;
    }
}

/// How an assistant block ended: the durable time it stopped taking
/// output, and whether its run was cancelled or interrupted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AssistantEnd {
    pub at: jiff::Timestamp,
    pub stopped: bool,
}

/// Generation metrics accumulated across one assistant block's committed
/// turns: output tokens and generation wall time summed over exactly the
/// turns with a known positive span (never mixing measured and unmeasured
/// generation), plus the total context occupied at the end of the last
/// committed turn (its `input_tokens + output_tokens`).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct AssistantTurnMetrics {
    pub timed_output_tokens: u64,
    pub generation: Duration,
    pub timed_turns: u32,
    pub context_tokens: Option<u64>,
    pub estimated_cost_pico_usd: Option<u64>,
    cost_unpriced: bool,
}

impl AssistantTurnMetrics {
    fn record_cost(&mut self, cost: Option<u64>) {
        if self.cost_unpriced {
            return;
        }
        let Some(cost) = cost else {
            self.estimated_cost_pico_usd = None;
            self.cost_unpriced = true;
            return;
        };
        self.estimated_cost_pico_usd = self.estimated_cost_pico_usd.unwrap_or(0).checked_add(cost);
        if self.estimated_cost_pico_usd.is_none() {
            self.cost_unpriced = true;
        }
    }
}

/// A tool start buffered until its committed placeholder exists, linked by
/// the owning turn's exact content index.
#[derive(Clone, Copy, Debug)]
pub struct PendingToolRow {
    /// Durable time of the tool's start event.
    started_at: jiff::Timestamp,
    turn_seq: u64,
    content_index: u32,
    call_id: ToolCallId,
}

#[derive(Clone, Debug)]
pub struct IndexedToolCall {
    arguments: String,
}

/// Projection-only identity composed exclusively from frozen, secret-safe
/// protocol values. History indices are deliberately excluded so one logical
/// compatibility transition warns once without altering durable evidence.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum ReplayContextTransition {
    Adapter {
        found: SafeCode,
        expected: SafeCode,
    },
    ModelSelection {
        found: cookie_agent_protocol::ModelSelection,
        expected: cookie_agent_protocol::ModelSelection,
    },
    Variant {
        found: Option<VariantId>,
        expected: Option<VariantId>,
    },
    /// A persisted artifact failed validation for the current target (for
    /// example cross-adapter history after a model switch). Keyed by reason
    /// so one logical incompatibility warns once per model switch even
    /// though every later request re-evaluates the same history entries.
    InvalidPayload {
        reason: String,
    },
}

#[derive(Clone, Debug)]
pub struct ProducerMessageProjection {
    transcript_index: usize,
    producer_owner: ProducerOwner,
    reminder: Option<GoalReminderIdentity>,
    accepted_seq: u64,
    admission: Option<(RunId, u64)>,
    claims: HashSet<u64>,
    status: ProducerMessageStatus,
    discarded_seq: Option<u64>,
    consumed_run: Option<RunId>,
    consumption_recorded: bool,
}

#[derive(Clone, Debug)]
pub struct ProducerClaimProjection {
    pub run_id: RunId,
    pub(crate) message_ids: Vec<ProducerMessageId>,
}

/// What a session's ACP agent reported about its session
/// (`docs/site/specs/acp-agents.md` sections 5 and 10), each the latest
/// whole value.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AcpSessionView {
    /// The agent and its runtime, from the latest `acp_session_started`.
    pub agent: Option<AgentId>,
    pub runtime_id: Option<cookie_agent_protocol::RuntimeId>,
    /// The slash commands the agent offers, which the composers list as the
    /// agent's.
    pub commands: Vec<cookie_agent_protocol::AcpCommand>,
    /// The agent's config options (model, mode, effort, ...), which the
    /// session's details show and `session.agent_option.set` changes.
    pub options: Vec<cookie_agent_protocol::AcpConfigOption>,
    /// The values the session was created with for its agent's options
    /// (client protocol 1.26.0), which its ACP session starts with.
    pub starting_options: Vec<cookie_agent_protocol::AcpOptionChoice>,
    /// Whether the agent takes messages into its running turn, from the
    /// latest `acp_session_started` (client protocol 1.20.0).
    pub steering: bool,
    /// The `user_input_submitted` sequence numbers of the messages steered
    /// into the agent's running turn, which the transcript marks.
    pub steered: std::collections::HashSet<u64>,
    /// The session is the ACP agent's own subagent (`how: subagent`,
    /// client protocol 1.39.0): it takes no messages.
    pub subagent: bool,
    /// What cookie gave the agent's latest ACP session beyond the
    /// conversation, less the memory the memory row shows: the system
    /// prompt row shows it in place of the agent document's body.
    pub system_prompt: Option<AcpSystemPrompt>,
}

/// The system prompt in force (`docs/site/specs/session-setup.md` section
/// 5.2): the latest `system_prompt_composed` of any run, or a format-8
/// `run_started.agent`'s if that is later, else the creation snapshot's.
#[derive(Clone, Debug, PartialEq)]
pub struct SystemPrompt {
    /// The agent it was composed for: the run's `selection.agent`.
    pub agent: AgentId,
    pub composed_prompt: String,
    pub prompt_fingerprint: cookie_agent_protocol::Sha256Digest,
    /// A run's, rather than the one the session was created with.
    pub from_run: bool,
}

/// The context cookie gave an ACP session, as the system prompt row shows
/// it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AcpSystemPrompt {
    /// Its parts as sent, less the memory snapshot turn.
    pub text: String,
    /// Whether it was appended to the agent's own system prompt (`true`)
    /// or sent ahead of its first prompt (`false`); `None` in a record an
    /// older daemon wrote.
    pub appended: Option<bool>,
}

impl AcpSessionView {
    /// The agent's commands whose name starts with `prefix` (without the
    /// `/`), in the agent's order.
    pub fn commands_matching<'a>(
        &'a self,
        prefix: &'a str,
    ) -> impl Iterator<Item = &'a cookie_agent_protocol::AcpCommand> + 'a {
        self.commands
            .iter()
            .filter(move |command| command.name.starts_with(prefix))
    }

    /// How a message sent to steer reaches the session's agent while it
    /// runs: `Some(true)` into its running turn, `Some(false)` only with
    /// its next turn (an ACP agent without the steering extension), `None`
    /// when `run_agent` is not the session's ACP agent.
    pub fn steers_into_turn(&self, run_agent: Option<&AgentId>) -> Option<bool> {
        (self.agent.is_some() && self.agent.as_ref() == run_agent).then_some(self.steering)
    }

    /// Why the composer sends nothing in this session: it is the agent's
    /// own subagent, which works only on what its parent gives it.
    pub fn refusal(&self) -> Option<String> {
        self.subagent.then(|| {
            let agent = self
                .agent
                .as_ref()
                .map_or_else(|| "the agent".to_owned(), |agent| format!("`{agent}`"));
            format!(
                "This is {agent}'s own subagent: it works on what its parent gives it and takes no messages."
            )
        })
    }

    /// Whether `name` is one of the agent's commands.
    pub fn has_command(&self, name: &str) -> bool {
        self.commands.iter().any(|command| command.name == name)
    }

    /// Whether the agent's own command stands in for cookie's `name`: the
    /// clients list the agent's, not cookie's (`compact` and `goal`).
    pub fn replaces(&self, name: &str) -> bool {
        AGENT_REPLACED_COMMANDS.contains(&name) && self.has_command(name)
    }
}

/// Cookie's commands an ACP agent's own command of the same name replaces.
/// The agent's `compact` runs as cookie's compaction, which waits for it.
pub const AGENT_REPLACED_COMMANDS: [&str; 2] = ["compact", "goal"];

/// How many of a session's calls run, compactions summarize, and producer
/// messages wait for a run, kept by the reducer as it changes each, so a
/// client asks at every frame without scanning the session.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BusyCounts {
    running_tools: usize,
    compacting: usize,
    waiting_producers: usize,
}

impl BusyCounts {
    /// A call went from `before` to `after` (`None` when it was or is not
    /// known).
    pub(crate) fn tool(&mut self, before: Option<&ToolStatus>, after: Option<&ToolStatus>) {
        let running = |status: Option<&ToolStatus>| status == Some(&ToolStatus::Running);
        match (running(before), running(after)) {
            (false, true) => self.running_tools += 1,
            (true, false) => self.running_tools = self.running_tools.saturating_sub(1),
            _ => {}
        }
    }

    /// `item` joined the transcript.
    pub(crate) fn pushed(&mut self, item: &TranscriptItem) {
        match item {
            TranscriptItem::Compacting { .. } => self.compacting += 1,
            TranscriptItem::ProducerMessage { status, .. } => self.producer(None, Some(*status)),
            _ => {}
        }
    }

    /// `item` left the transcript.
    pub(crate) fn removed(&mut self, item: &TranscriptItem) {
        match item {
            TranscriptItem::Compacting { .. } => {
                self.compacting = self.compacting.saturating_sub(1);
            }
            TranscriptItem::ProducerMessage { status, .. } => self.producer(Some(*status), None),
            _ => {}
        }
    }

    /// A producer message's row went from `before` to `after`.
    pub(crate) fn producer(
        &mut self,
        before: Option<ProducerMessageStatus>,
        after: Option<ProducerMessageStatus>,
    ) {
        let waiting = |status: Option<ProducerMessageStatus>| {
            matches!(
                status,
                Some(ProducerMessageStatus::Pending | ProducerMessageStatus::Admitted)
            )
        };
        match (waiting(before), waiting(after)) {
            (false, true) => self.waiting_producers += 1,
            (true, false) => self.waiting_producers = self.waiting_producers.saturating_sub(1),
            _ => {}
        }
    }
}

/// One `<attach …/>` tag of a reply and how it resolved.
#[derive(Clone, Debug, PartialEq)]
pub struct MessageAttachment {
    pub tag: cookie_agent_protocol::AttachTag,
    pub outcome: cookie_agent_protocol::AttachmentOutcome,
}

/// Hashes `value`'s `Debug` text into `hasher` without building the string,
/// for a cache key of a type with no `Hash` that is read every frame.
pub fn hash_debug(value: &impl std::fmt::Debug, hasher: &mut impl std::hash::Hasher) {
    use std::fmt::Write as _;

    struct Writer<'a, H>(&'a mut H);
    impl<H: std::hash::Hasher> std::fmt::Write for Writer<'_, H> {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            self.0.write(text.as_bytes());
            Ok(())
        }
    }
    let _ = write!(Writer(hasher), "{value:?}");
}

impl SessionState {
    /// The text child `child_id`'s turn and part, once it is committed.
    #[must_use]
    pub fn text_part(&self, child_id: u64) -> Option<(u64, u32)> {
        self.text_parts.get(&child_id).copied()
    }

    /// The attachments of the text child `child_id`, by ordinal; `None`
    /// while it is not committed or none resolved.
    #[must_use]
    pub fn attachments_of(
        &self,
        child_id: u64,
    ) -> Option<&std::collections::BTreeMap<u32, MessageAttachment>> {
        self.attachments.get(&self.text_part(child_id)?)
    }
}

/// Per-session projection of persisted events and live output.
#[derive(Clone, Debug, Default)]
pub struct SessionState {
    /// Changes whenever the visible projection mutates, for UI cache invalidation.
    pub version: u64,
    pub generation: u64,
    pub last_seq: u64,
    /// When the newest reduced event was written. With [`Self::last_seq`], it
    /// lets a reader that comes back learn a revert replaced that event.
    pub last_event_at: Option<jiff::Timestamp>,
    /// Creation-event time, used as the deterministic sibling-order fallback.
    pub created_at: Option<jiff::Timestamp>,
    /// Latest user submission or delegate/steer tool start in this session.
    pub last_agent_activity: Option<jiff::Timestamp>,
    pub active_run: Option<RunId>,
    pub cwd_identity: Option<cookie_agent_protocol::CwdIdentity>,
    /// Total context occupied at the end of the latest committed turn
    /// (`input_tokens + output_tokens`); `None` when the turn reported no
    /// usage, so the bottom bar hides its context segment. An ACP agent's
    /// turns report none: its latest context use (`acp_session_updated`
    /// `context`) stands instead.
    pub context_tokens: Option<u64>,
    /// The context window `context_tokens` fills, when the session says it:
    /// an ACP agent's, which no model catalog lists. `None` for a model's
    /// turns, whose window the catalog gives.
    pub context_window: Option<u64>,
    /// The prompt cache of the session's latest request: when it was sent
    /// and how long it lives (`docs/site/specs/cache-aware-idle.md`
    /// section 4.5). `None` before a request with a cache TTL, and after a
    /// checkpoint until the next one.
    pub cache_clock: Option<cache::CacheClock>,
    /// When the latest model request went out, for the cache clock its
    /// usage starts.
    pub request_sent_at: Option<jiff::Timestamp>,
    /// Latest authoritative session usage cost fetched from the engine.
    /// `None` covers both not-yet-fetched and unpriced usage; both hide the
    /// bottom-bar segment.
    pub estimated_cost_usd: Option<f64>,
    /// The agent of the latest accepted `RunStarted` (`selection.agent`),
    /// else the session's creation agent.
    pub run_agent: Option<AgentId>,
    /// The parent's models a delegated session inherited because its agent
    /// names none: `session_created.inherited_models`, or in a format-8 log
    /// the creation snapshot's chain, which admission reads the same way.
    pub inherited_models: Vec<cookie_agent_protocol::ModelSelection>,
    /// The session this one was delegated from, from `SessionCreated`:
    /// its messages show as user messages sent via the parent agent
    /// ([`rows::producer_bubble`]).
    pub parent_session: Option<cookie_agent_protocol::SessionId>,
    /// The system prompt in force.
    pub system_prompt: Option<Box<SystemPrompt>>,
    /// Tool names of the latest `ModelToolsPublished`: what the model was
    /// last offered.
    pub model_tools: Option<std::sync::Arc<[String]>>,
    /// The tools of `model_tools` that request sent deferred and not yet
    /// loaded: searchable rather than provided.
    pub model_deferred_tools: std::sync::Arc<[String]>,
    /// The deferred tools announcements since the latest checkpoint, each
    /// as the model reads it: the deferred tools prompt.
    pub deferred_announcements: Vec<String>,
    /// The latest `session_tool_exposure_set` of a log of history format 8
    /// or older, which the next one's row compares against. The session's
    /// choices are in [`Self::settings`].
    pub tool_exposure: cookie_agent_protocol::ToolExposure,
    /// The group each announced, still-loadable deferred tool belongs to.
    pub deferred_tool_groups: std::collections::BTreeMap<String, String>,
    /// The session's settings (its model and tool exposure), and the
    /// selection it was created with, as the latest `SessionMeta` handed to
    /// [`StateStore::note_session_meta`] lists them: no event carries them
    /// from history format 9 on (`docs/site/specs/session-setup.md`).
    pub settings: cookie_agent_protocol::SessionMetaSettings,
    pub creation_selection: Option<cookie_agent_protocol::RunSelection>,
    /// The session's runtime attachments, folded from its attach and detach
    /// events.
    pub runtime_attachments: cookie_agent_protocol::RuntimeAttachmentFold,
    /// The runtimes the session's calls ran on (`call_machines`), which keep
    /// a machine labelled after it is detached.
    pub call_runtimes: std::collections::BTreeSet<cookie_agent_protocol::RuntimeId>,
    pub goal: Option<GoalState>,
    /// What the session's ACP agent reported: its slash commands and its
    /// config options. Empty for a session of a daemon agent.
    pub acp: AcpSessionView,
    /// Why the session's automatic runs are held, while they are
    /// (`docs/site/specs/held-sessions.md`): the latest
    /// `automatic_runs_held` with no resume or submitted user input since.
    pub held: Option<cookie_agent_protocol::Open<cookie_agent_protocol::HeldReason>>,
    pub transcript: Vec<TranscriptItem>,
    /// The reduced mode's folds of the transcript at the latest version
    /// asked for ([`SessionState::fold_plan`]).
    pub folds: transcript_mode::FoldCache,
    /// What the session is busy with, counted as the reducer changes it.
    pub busy: BusyCounts,
    /// Durable insertion time per transcript item id. Cross-session rows such
    /// as aggregated descendant warnings merge into a viewed transcript by
    /// this time, so mid-conversation breaks render at their chronological
    /// position instead of the bottom.
    pub item_times: HashMap<u64, jiff::Timestamp>,
    /// The engine's pending-input lane for this session, reduced purely
    /// from admission/promotion/recall events: steered messages the model
    /// has not seen yet. Source of the queue strip between the conversation
    /// pane and the composer.
    pub pending_inputs: VecDeque<PendingInput>,
    /// A daemon restart ended the run `pending_inputs` waited on: they wait
    /// for the session's next run, which takes them all
    /// (`docs/site/specs/restart-recovery.md` section 5).
    pub pending_carried: bool,
    /// The compaction row whose summary landed: the checkpoint it commits
    /// next replaces the row where it stands.
    pub landed_compaction: Option<u64>,
    /// Runs whose initial (non-lane) input has already been submitted.
    /// Later submissions for the same run are pending-lane promotions.
    pub initial_input_submitted: HashSet<RunId>,
    /// The rows of the input the active run took in, each moved to where
    /// the run took it, and how many turns the run has committed: a cut of
    /// earlier thinking found at the start of the run shows before them
    /// (frozen context spec, section 7.1).
    pub run_input_rows: Vec<u64>,
    pub run_turns: u32,
    /// The files each submitted user message attached, by the message's
    /// `seq`, for clients that show them.
    pub user_files: HashMap<u64, Vec<cookie_agent_protocol::ArtifactRef>>,
    /// The share link's label of each user message a guest sent, by its
    /// sequence (`docs/site/specs/conversation-shares.md` section 7).
    pub guest_labels: HashMap<u64, String>,
    /// The origin of each user message that is a cron job's or webhook's
    /// thread prompt, by its sequence, for clients to label it with its
    /// sender ([`crate::webhook::thread_prompt_label`]) instead of as the
    /// user's (`docs/site/specs/webhooks.md` section 7.5).
    pub thread_prompt_origins: HashMap<u64, cookie_agent_protocol::EventOrigin>,
    /// Each user message that is the task an agent delegated the session
    /// with, by its sequence: the parent's bubble and the message as the
    /// model reads it, envelope and all
    /// ([`rows::delegated_task_bubble`]). Clients show it as the parent's
    /// message, not the user's.
    pub delegated_tasks: HashMap<u64, (rows::MessageBubble, String)>,
    /// Where each committed text child stands in its model turn: its
    /// `model_turn_seq` and `content_index`, by the child's ID, which its
    /// attachments are keyed by.
    pub text_parts: HashMap<u64, (u64, u32)>,
    /// The `model_turn_committed` each committed text child came with, by
    /// the child's ID: where a revert or fork that keeps the text cuts
    /// ([`SessionState::text_point`]).
    pub text_commits: HashMap<u64, u64>,
    /// The attachments of each text part (`<attach …/>` tags), by the
    /// part's `model_turn_seq` and `content_index`, then by the tag's
    /// ordinal: each as its latest `assistant_attachment` says.
    pub attachments: HashMap<(u64, u32), std::collections::BTreeMap<u32, MessageAttachment>>,
    /// Pending inputs the engine voided at run end (no per-entry events),
    /// parked here until the UI restores their text into the composer —
    /// user text is never silently lost. Drained by the UI on sight.
    pub voided_inputs: Vec<VoidedInput>,
    /// What this session's records say of each input key a client chose
    /// (see [`outbox::InputKey`]).
    pub input_keys: HashMap<cookie_agent_protocol::ClientRunId, outbox::InputKey>,
    /// Inputs queued behind the running run, from every client.
    pub queued_inputs: cookie_agent_protocol::QueuedInputs,
    /// The id of the transcript item pushed last (see `push_item`).
    pub next_transcript_id: u64,
    /// The sequence of the event being reduced, which the ids of the
    /// transcript items it pushes derive from (see `push_item`).
    pub item_id_seq: u64,
    /// Ids handed to parts opened by live-only output, which has no durable
    /// sequence to derive one from. See `LIVE_PART_ID_BASE`.
    pub next_live_part_id: u64,
    pub open_assistant: Option<OpenAssistantProjection>,
    /// The current live text segment's leading whitespace, not yet visible.
    pub pending_assistant_text: Option<(AttemptId, String)>,
    /// Elapsed thinking time per sealed thinking part, keyed by
    /// `(item_id, part_id)` and derived from durable event timestamps.
    pub thinking_durations: HashMap<(u64, u64), Duration>,
    /// When each unfinished attempt's streamed parts began, from its durable
    /// `ModelOutputStarted` marks. Its commit times its thinking from these,
    /// identically live and on replay, where the deltas themselves are gone.
    pub stream_marks: HashMap<AttemptId, Vec<(StreamedOutputKind, jiff::Timestamp)>>,
    /// Durable event timestamps by sequence, pruned at each committed
    /// turn's input boundary; backs replay-exact generation durations.
    pub event_timestamps: BTreeMap<u64, jiff::Timestamp>,
    /// Generation metrics per assistant item, accumulated from committed
    /// turns, for the subordinate footer row at the end of the block.
    pub assistant_metrics: HashMap<u64, AssistantTurnMetrics>,
    pub open_run_assistant: Option<RunAssistantProjection>,
    /// Assistant blocks whose run ended in `RunInterrupted`; their footer
    /// reads `… · interrupted`.
    pub interrupted_assistant_items: HashSet<u64>,
    pub attempts: HashMap<AttemptId, AttemptProjection>,
    /// The latest attempt until its first delta, commit, or abandonment.
    pub pending_attempt: Option<AttemptId>,
    pub tools: HashMap<ToolCallId, ToolCallState>,
    /// The latest tool termination: its sequence, call, and run. A
    /// `memory_changed` an older daemon recorded right after it folds into
    /// that call's row.
    pub last_tool_termination: Option<(u64, ToolCallId, Option<RunId>)>,
    /// The session's background calls, as the daemon last reported them.
    pub background_calls: Vec<cookie_agent_protocol::BackgroundCall>,
    /// Buffered tool rows awaiting their committed placeholder, keyed by
    /// the owning turn's content index so starts/completions cannot reorder.
    pub pending_tool_rows: Vec<PendingToolRow>,
    /// Durable tool input indexed from committed turn content:
    /// (model_turn_seq, model_call_id) → arguments JSON, for expanded rows.
    pub turn_tool_index: HashMap<(u64, String), IndexedToolCall>,
    /// The assistant item owning each committed model-turn sequence.
    pub turn_items: HashMap<u64, u64>,
    /// User-visible replay compatibility transitions already projected since
    /// the replay evaluations last changed model. Every later request on
    /// the same model re-evaluates the same history, in this run or the
    /// next, without creating another logical transition; a switch to
    /// another model (and back) starts a new one.
    pub replay_context_warnings: HashSet<ReplayContextTransition>,
    /// The selection fingerprint of the model the last replay evaluation
    /// ran on: a different one clears `replay_context_warnings`.
    pub replay_context_model: Option<Sha256Digest>,
    /// Adapter warnings already surfaced for a run. After a model fallback the
    /// same reconstruction warnings regenerate on every committed turn; each
    /// distinct warning text is shown only once per run.
    pub model_turn_warnings: HashSet<(RunId, String)>,
    pub goal_revisions: HashMap<GoalId, u64>,
    pub producer_messages: HashMap<ProducerMessageId, ProducerMessageProjection>,
    pub producer_dedup: HashMap<(ProducerOwner, ProducerIdempotencyKey), ProducerMessageId>,
    pub producer_claims: HashMap<u64, ProducerClaimProjection>,
    pub terminal_runs: HashSet<RunId>,
    pub approvals: Vec<ApprovalState>,
    /// What the approval reviewer decided about each call it reviewed, kept
    /// after the approval ends, for the call's row (UX review #14).
    pub tool_reviews: HashMap<ToolCallId, ToolReview>,
    /// The questions an agent asked the user that still wait for an
    /// answer, oldest first.
    pub questions: Vec<elicitation::QuestionState>,
    /// The transcript row of each question an agent asked, by its ID: the
    /// row splits the run's work where it was asked, and says the answer.
    pub question_rows: HashMap<cookie_agent_protocol::ElicitationId, u64>,
    /// AGENTS.md entries loaded by the latest run and by the run before it,
    /// per attachment (events without one count as `local`). A run loads
    /// one event per coding attachment that returned a file. A row appears
    /// only when an attachment's context differs from its previous run's,
    /// so turning AGENTS.md off and back on shows again even when the files
    /// are unchanged.
    pub agent_md_latest_run: AgentMdByAttachment,
    pub agent_md_previous_run: AgentMdByAttachment,
    /// The latest run's `AGENTS.md` loads, the latest of each source in
    /// log order, which the model's `AGENTS.md` turn is made of.
    pub agent_md_sources: Vec<AgentMdSourceState>,
    /// The ID of the latest run's `AGENTS.md` row, once it has one.
    pub agent_md_row: Option<u64>,
    /// The attempts whose committed turn an interrupt cut off with content
    /// left, which later requests follow with the interrupt marker; true
    /// when the note quoting it went into the reply's block.
    pub interrupt_marked: HashMap<AttemptId, bool>,
    /// The run whose next abandoned attempt a refusal of stale reasoning
    /// ended: the cut that recovers from it comes first, so the attempt
    /// shows as the cut's row, not as a failure.
    pub reasoning_refusal_recovered: Option<RunId>,
    /// The memory turn the latest memory row shows; empty once memory left
    /// the model's context, `None` before any row. A snapshot that renders
    /// the same turn adds no row.
    pub memory_turn: Option<String>,
    /// How many messages each ended tool call emitted, for the marker the
    /// model reads once its output is elided; calls that emitted none are
    /// left out.
    pub tool_emitted_messages: HashMap<ToolCallId, usize>,
    /// How each sealed assistant block ended: its run finished, or a row
    /// split the run's output into a new block below it.
    pub assistant_ends: HashMap<u64, AssistantEnd>,
    /// The run each assistant block belongs to, when it has one.
    pub assistant_runs: HashMap<u64, RunId>,
    /// Each run's `run_finished` sequence and its block the transcript
    /// shows last, and the sequences where something starts that a reply
    /// before it does not hold: a run, and outside any run a producer's
    /// message, a goal, or a compaction. Where a revert or fork that keeps a
    /// reply cuts ([`SessionState::reply_cut`]).
    pub run_finishes: HashMap<RunId, u64>,
    pub run_last_blocks: HashMap<RunId, u64>,
    pub reply_boundaries: std::collections::BTreeSet<u64>,
    /// The sequence and time of the latest end of an ACP agent's background
    /// command, whose settling ends last.
    pub last_background_ended: Option<(u64, jiff::Timestamp)>,
    /// What of the session's history the display view has not loaded.
    pub history: history::HistoryState,
}

/// One source of the latest run's `AGENTS.md` turn.
#[derive(Clone, Debug)]
pub struct AgentMdSourceState {
    /// The attachment's name, or `project:<id>` for a project's file.
    pub key: String,
    pub attachment: String,
    pub project: bool,
    pub user: bool,
    pub workspace: Option<cookie_agent_protocol::AgentMdWorkspace>,
    pub entries: Vec<cookie_agent_protocol::AgentMdEntry>,
}

/// AGENTS.md entries keyed by the attachment that loaded them.
pub(crate) type AgentMdByAttachment =
    std::collections::BTreeMap<String, Vec<cookie_agent_protocol::AgentMdEntry>>;

/// When a background command that ended at `ended_at` stops settling.
fn background_settles_at(ended_at: jiff::Timestamp) -> jiff::Timestamp {
    jiff::SignedDuration::try_from(cookie_agent_protocol::ACP_BACKGROUND_SETTLE)
        .ok()
        .and_then(|window| ended_at.checked_add(window).ok())
        .unwrap_or(ended_at)
}

impl SessionState {
    /// The text of the user message `seq` as a person copies it: its text,
    /// then each of its files as an [`attachment_chip`] line; `None` when
    /// the transcript does not show it.
    #[must_use]
    pub fn user_message_text(&self, seq: u64) -> Option<String> {
        let markdown = self.transcript.iter().find_map(|item| match item {
            TranscriptItem::User {
                seq: item_seq,
                markdown,
                ..
            } if *item_seq == seq => Some(markdown.as_str()),
            _ => None,
        })?;
        let lines = std::iter::once(markdown.to_owned())
            .filter(|text| !text.is_empty())
            .chain(
                self.user_files
                    .get(&seq)
                    .into_iter()
                    .flatten()
                    .map(attachment_chip),
            )
            .collect::<Vec<_>>();
        Some(lines.join("\n"))
    }

    /// Changes a call's view state outside any event, such as content loaded
    /// on request, and has its row drawn again. Returns whether the call is
    /// known.
    pub fn update_tool(
        &mut self,
        call_id: ToolCallId,
        update: impl FnOnce(&mut ToolCallState),
    ) -> bool {
        let Some(tool) = self.tools.get_mut(&call_id) else {
            return false;
        };
        let before = tool.status.clone();
        update(tool);
        self.busy.tool(Some(&before), Some(&tool.status));
        tool.revision = next_tool_revision();
        bump_tool_item(self, call_id);
        true
    }

    pub fn is_open_assistant_part(&self, item_id: u64, part_id: u64) -> bool {
        self.open_assistant
            .is_some_and(|open| open.item_id == item_id && open.part_id == part_id)
    }

    /// Whether the text part `part_id` of the block `item_id` is still
    /// streaming.
    pub fn is_open_text(&self, item_id: u64, part_id: u64) -> bool {
        self.open_assistant.is_some_and(|open| {
            open.item_id == item_id
                && open.part_id == part_id
                && open.kind == AssistantPartKind::Text
        })
    }

    pub fn is_open_thinking(&self, item_id: u64, part_id: u64) -> bool {
        self.open_assistant.is_some_and(|open| {
            open.item_id == item_id
                && open.part_id == part_id
                && open.kind == AssistantPartKind::Thinking
        })
    }

    /// Whether any assistant part is still streaming thinking content.
    pub fn has_open_thinking(&self) -> bool {
        self.open_assistant
            .is_some_and(|open| open.kind == AssistantPartKind::Thinking)
    }

    /// Whether any tool call in this session is still running.
    pub fn has_running_tool(&self) -> bool {
        self.busy.running_tools > 0
    }

    /// Whether a context compaction is still producing its summary.
    pub fn is_compacting(&self) -> bool {
        self.busy.compacting > 0
    }

    /// How long the compaction row `item_id` has been in progress at `now`.
    #[must_use]
    pub fn compacting_for(&self, item_id: u64, now: jiff::Timestamp) -> std::time::Duration {
        self.item_time(item_id)
            .and_then(|started| std::time::Duration::try_from(now.duration_since(started)).ok())
            .unwrap_or_default()
    }

    /// Whether the summary of the compaction row `item_id` landed, and the
    /// row waits for the checkpoint it commits.
    #[must_use]
    pub fn compaction_summary_landed(&self, item_id: u64) -> bool {
        self.landed_compaction == Some(item_id)
    }

    /// The session's selection: the one its settings hold, or with none
    /// the one it was created with.
    #[must_use]
    pub fn selection(&self) -> Option<&cookie_agent_protocol::RunSelection> {
        self.settings
            .model
            .as_ref()
            .map(|model| &model.selection)
            .or(self.creation_selection.as_ref())
    }

    /// The model the session's next request runs on, as far as the client
    /// knows: its latest run's, or the one picked since. A compaction's
    /// window serves it only when it is the window's own.
    #[must_use]
    pub fn current_model(&self) -> Option<&cookie_agent_protocol::ModelSelection> {
        self.selection().map(|selection| &selection.model)
    }

    /// Whether the failed compaction row `item_id` offers to compact again:
    /// the session is idle, and no compaction came after it.
    #[must_use]
    pub fn compaction_retry_offered(&self, item_id: u64) -> bool {
        self.active_run.is_none()
            && !self.is_compacting()
            && self
                .transcript
                .iter()
                .rev()
                .find(|item| {
                    matches!(
                        item,
                        TranscriptItem::Compacting { .. }
                            | TranscriptItem::Compaction { .. }
                            | TranscriptItem::CompactionFailed { .. }
                            | TranscriptItem::AgentCompaction { .. }
                    )
                })
                .is_some_and(|item| item.id() == item_id)
    }

    /// Whether the newest row shown is a compaction in progress: a run
    /// waits on it, and its row says so, not a spinner of the run's.
    /// Diagnostics below `level` and messages not shown yet draw nothing.
    #[must_use]
    pub fn compaction_is_last(&self, level: EventLevel) -> bool {
        self.is_compacting()
            && matches!(
                self.transcript.iter().rev().find(|item| match item {
                    TranscriptItem::Event { level: shown, .. } => *shown >= level,
                    TranscriptItem::ProducerMessage { status, .. } => !matches!(
                        status,
                        ProducerMessageStatus::Pending | ProducerMessageStatus::Admitted
                    ),
                    _ => true,
                }),
                Some(TranscriptItem::Compacting { .. })
            )
    }

    /// Whether the ACP agent's background command that ended at `seq` and
    /// `ended_at` still settles at `now`: the agent may yet follow up, as no
    /// run is open, nothing started since, and the time since is short
    /// (`docs/site/specs/acp-v2.md` section 9). Worked out here, not told by
    /// the daemon, so a row of old history never shows it.
    #[must_use]
    pub fn background_settling(
        &self,
        seq: u64,
        ended_at: jiff::Timestamp,
        now: jiff::Timestamp,
    ) -> bool {
        self.active_run.is_none()
            && self.reply_boundaries.range(seq..).next().is_none()
            && now < background_settles_at(ended_at)
    }

    /// When the session's last settling background command stops settling;
    /// `None` when none settles at `now`.
    #[must_use]
    pub fn background_settles_at(&self, now: jiff::Timestamp) -> Option<jiff::Timestamp> {
        let (seq, ended_at) = self.last_background_ended?;
        self.background_settling(seq, ended_at, now)
            .then(|| background_settles_at(ended_at))
    }

    /// Whether any producer message is waiting for a model run to claim it.
    pub fn has_pending_producers(&self) -> bool {
        self.busy.waiting_producers > 0
    }

    /// How many producer messages wait for a model run to claim them.
    pub fn waiting_producers(&self) -> usize {
        self.busy.waiting_producers
    }

    /// Counts [`Self::busy`] again from the projection, for one whose
    /// calls or rows were changed outside the reducer, as a test builds
    /// one by hand.
    pub fn recount_busy(&mut self) {
        let mut busy = BusyCounts::default();
        for tool in self.tools.values() {
            busy.tool(None, Some(&tool.status));
        }
        for item in &self.transcript {
            busy.pushed(item);
        }
        self.busy = busy;
    }

    /// The sealed elapsed thinking duration for one part, when known.
    pub fn thinking_duration(&self, item_id: u64, part_id: u64) -> Option<Duration> {
        self.thinking_durations.get(&(item_id, part_id)).copied()
    }

    /// Durable insertion time of one transcript item, when tracked.
    pub fn item_time(&self, item_id: u64) -> Option<jiff::Timestamp> {
        self.item_times.get(&item_id).copied()
    }

    /// Whether the assistant block `item_id` still takes output: it is its
    /// run's open block. A row after it only makes a split pending; the
    /// block works on (its streaming part, its running calls) until the
    /// run's next segment opens a block below the row and seals it.
    pub fn assistant_live(&self, item_id: u64) -> bool {
        !self.assistant_ends.contains_key(&item_id)
            && self
                .open_run_assistant
                .as_ref()
                .is_some_and(|projection| projection.item_id == item_id)
    }

    /// How the assistant block `item_id` ended, once it did.
    pub fn assistant_end(&self, item_id: u64) -> Option<AssistantEnd> {
        self.assistant_ends.get(&item_id).copied()
    }

    /// When the newest child of the assistant block `item_id` entered it.
    pub(crate) fn assistant_last_child_time(&self, item_id: u64) -> Option<jiff::Timestamp> {
        self.transcript.iter().rev().find_map(|item| match item {
            TranscriptItem::Assistant {
                id, child_times, ..
            } if *id == item_id => child_times.iter().max().copied(),
            _ => None,
        })
    }

    /// Mark the open run block split-pending so the next new segment opens a
    /// fresh block below an interleaved event row. This holds while the run
    /// streams and between its turns alike: output that happens after the
    /// row must never render above it.
    pub(crate) fn mark_event_split_pending(&mut self, at: jiff::Timestamp) {
        if let Some(projection) = self.open_run_assistant.as_mut() {
            projection.mark_split_pending(at);
        }
    }

    /// Split the run's open block at an attempt-boundary row (an abandoned
    /// attempt, a model fallback). Such a row lands after the attempt closed,
    /// so the streaming-only rule above never fires, yet the next attempt
    /// happened after it: its output must open a fresh block below the row
    /// rather than continue the block above.
    pub(crate) fn mark_attempt_boundary_split(
        &mut self,
        run_id: Option<RunId>,
        at: jiff::Timestamp,
    ) {
        if let Some(projection) = self
            .open_run_assistant
            .as_mut()
            .filter(|projection| Some(projection.run_id) == run_id)
        {
            projection.mark_split_pending(at);
        }
    }

    /// Split the open run block at a committed context checkpoint. A
    /// checkpoint is durable context history the run's output must not
    /// straddle, so unlike an interleaved event row — which splits only while
    /// something streams — it always splits: the next new segment (part, tool
    /// call, or attempt) opens a fresh block below the compaction row. A block
    /// that never committed anything (an abandoned attempt's pruned partials)
    /// has nothing to split off: its index comes back instead — with any split
    /// an earlier row left pending consumed, exactly as relocating an empty
    /// block does for a mid-stream row — so the caller can move the block
    /// itself below the row and the retry keeps using it, rather than leaving
    /// an empty header stranded on either side of the marker.
    pub(crate) fn split_run_at_compaction(&mut self, at: jiff::Timestamp) -> Option<usize> {
        let item_id = self
            .open_run_assistant
            .as_ref()
            .map(|projection| projection.item_id)?;
        let index = self
            .transcript
            .iter()
            .rposition(|item| item.id() == item_id)?;
        if matches!(
            &self.transcript[index],
            TranscriptItem::Assistant {
                children,
                committed_turn_seq,
                ..
            } if children.is_empty() && committed_turn_seq.is_none()
        ) {
            // The relocated block is the one the next segment continues in, so
            // moving it consumes any split left pending by an earlier row
            // instead of making the retry open a second block around it.
            let projection = self
                .open_run_assistant
                .as_mut()
                .expect("located run projection");
            projection.clear_split();
            projection.committed_prefix = 0;
            return Some(index);
        }
        self.open_run_assistant
            .as_mut()
            .expect("located run projection")
            .mark_split_pending(at);
        None
    }
}

/// Reduces what a replay from the view's cursor read onto the visible
/// projection, as one change. A replay is durable history: an open reply
/// it continues is closed first, and it never restores unsent input.
fn catch_up(state: &mut SessionState, events: Vec<Replayed>) {
    close_open_assistant(state, jiff::Timestamp::now());
    for replayed in events {
        match replayed {
            Replayed::Event(event) if event.seq > state.last_seq => {
                state.last_seq = event.seq;
                reduce_event_from(
                    state,
                    event.session_id,
                    event.run_id,
                    event.seq,
                    event.timestamp,
                    event.origin,
                    event.payload,
                );
            }
            Replayed::Unknown(event) if event.seq > state.last_seq => {
                state.last_seq = event.seq;
                push_unknown_event_row(state, &event);
            }
            Replayed::Event(_) | Replayed::Unknown(_) => {}
        }
    }
    state.voided_inputs.clear();
    state.version = state.version.wrapping_add(1);
}

/// An event a newer daemon wrote that this build cannot read changes
/// nothing; the debug view shows a dim row naming its type.
fn push_unknown_event_row(state: &mut SessionState, event: &cookie_agent_protocol::UnknownEvent) {
    state.item_id_seq = event.seq;
    push_event(
        state,
        EventLevel::Debug,
        format!(
            "event `{}` (seq {}) is from a newer cookie and is not shown",
            event.tag, event.seq
        ),
        event.timestamp,
    );
}

/// All currently observed session projections.
#[derive(Clone, Debug, Default)]
pub struct StateStore {
    pub sessions: HashMap<SessionId, SessionState>,
    quarantined_sessions: HashSet<SessionId>,
    /// Sessions whose projection only a full replay can bring up to date:
    /// a revert cut their log, or they were evicted. Live events for them
    /// are left to that replay, which the client runs next.
    awaiting_rebuild: HashSet<SessionId>,
    replays: HashMap<SessionId, ReplayProgress>,
    /// The display view's held history of each session opened in it.
    histories: HashMap<SessionId, history::HeldHistory>,
    /// Distinguishes history RPCs even across retries and replaced windows.
    history_read_serial: u64,
    /// How many `background.changed` notifications each session had, which
    /// a `session.background.list` answer checks before it is installed.
    background_changes: HashMap<SessionId, u64>,
    /// The messages this client sent that their sessions have not recorded
    /// yet (`docs/site/specs/send-feedback.md`).
    pub outbox: outbox::Outbox,
    /// This client's input handed back for a session it was not showing,
    /// kept here rather than in the session's projection so letting the
    /// session go does not drop it.
    parked_inputs: HashMap<SessionId, Vec<ComposerInput>>,
    /// Each listed session's creation selection and settings, from its
    /// latest `SessionMeta` ([`Self::note_session_meta`]), which a
    /// projection built anew takes.
    session_settings: HashMap<SessionId, (RunSelection, SessionMetaSettings)>,
}

/// A projection with nothing folded yet, holding the settings `known`
/// ([`StateStore::note_session_meta`]).
fn fresh_state(known: Option<&(RunSelection, SessionMetaSettings)>) -> SessionState {
    let mut state = SessionState::default();
    if let Some((creation, settings)) = known {
        state.creation_selection = Some(creation.clone());
        state.settings = settings.clone();
    }
    state
}

/// The `background.changed` notifications a session had when its
/// background calls were asked for: see [`StateStore::background_mark`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackgroundMark(u64);

#[derive(Clone, Debug)]
struct ReplayProgress {
    generation: u64,
    final_seq: u64,
    /// What a replay in the display view adds to its events.
    history: Option<Box<cookie_agent_protocol_transport::ReplayHistory>>,
    /// The sequence of the last event the replay read.
    last_seq: u64,
    staged: Staged,
    deadline: Instant,
}

/// How far showing a session has got ([`StateStore::session_loading`]).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionLoading {
    /// Events read so far.
    pub read: u64,
    /// The events there are to read, when the replay knows.
    pub total: Option<u64>,
}

/// What a replay holds until its `ReplayEnd`.
#[derive(Clone, Debug)]
enum Staged {
    /// A full replay reduces into a projection of its own, which replaces
    /// the visible one.
    Rebuild(Box<SessionState>),
    /// A newest-first replay in the display view keeps its events, which
    /// fold after its window's header once the replay is complete.
    Held(Vec<Replayed>),
    /// A replay from the view's cursor keeps the events it reads, which
    /// reduce onto the visible projection once the replay is complete.
    CatchUp(Vec<Replayed>),
}

#[derive(Clone, Debug)]
enum Replayed {
    Event(Box<StoredEvent>),
    Unknown(Box<cookie_agent_protocol::UnknownEvent>),
}

impl Replayed {
    fn seq(&self) -> u64 {
        match self {
            Self::Event(event) => event.seq,
            Self::Unknown(event) => event.seq,
        }
    }

    fn timestamp(&self) -> jiff::Timestamp {
        match self {
            Self::Event(event) => event.timestamp,
            Self::Unknown(event) => event.timestamp,
        }
    }
}

/// Result of reducing one item from the client's ordered delivery stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeliveryOutcome {
    Applied,
    Gap { session_id: SessionId, cursor: u64 },
    ReplayFailed { session_id: SessionId },
}

const REPLAY_END_TIMEOUT: Duration = Duration::from_secs(5);

impl StateStore {
    /// Taken before `session.background.list` is asked for `session_id`,
    /// for [`Self::install_background_listing`].
    #[must_use]
    pub fn background_mark(&self, session_id: SessionId) -> BackgroundMark {
        BackgroundMark(
            self.background_changes
                .get(&session_id)
                .copied()
                .unwrap_or_default(),
        )
    }

    /// Installs `session.background.list`'s answer for `session_id`, asked
    /// for at `mark`, unless a `background.changed` came since: that
    /// notification is as new as the answer or newer, and the answer may
    /// have been read before it. Returns whether it was installed.
    pub fn install_background_listing(
        &mut self,
        session_id: SessionId,
        mark: BackgroundMark,
        calls: Vec<cookie_agent_protocol::BackgroundCall>,
    ) -> bool {
        if self.background_mark(session_id) != mark {
            return false;
        }
        self.sessions
            .entry(session_id)
            .or_default()
            .background_calls = calls;
        true
    }

    /// Reduce every delivery variant from the single client stream. Replay
    /// events reduce into a per-session scratch projection. The visible
    /// projection changes only through a validated `ReplayEnd` swap or live
    /// events after that replay's final sequence. Once a replay for a session
    /// is abandoned, that session's visible projection is immutable until a
    /// validated replacement replay ends.
    pub fn apply_delivery(&mut self, delivery: ClientDelivery) -> DeliveryOutcome {
        let outcome = self.apply_delivery_to_sessions(delivery);
        if !self.outbox.is_empty() {
            self.outbox.settle(&self.sessions);
        }
        outcome
    }

    fn apply_delivery_to_sessions(&mut self, delivery: ClientDelivery) -> DeliveryOutcome {
        match delivery {
            ClientDelivery::Live {
                message,
                generation,
            } => match *message {
                EventSubscriptionMessage::Transient { event } => {
                    self.apply_transient_for_generation(
                        std::sync::Arc::unwrap_or_clone(event),
                        generation,
                    );
                    DeliveryOutcome::Applied
                }
                EventSubscriptionMessage::Event { event } => {
                    let session_id = event.session_id;
                    if self.apply_event_for_generation(
                        std::sync::Arc::unwrap_or_clone(event),
                        generation,
                    ) {
                        DeliveryOutcome::Applied
                    } else {
                        let cursor = self
                            .sessions
                            .get(&session_id)
                            .map_or(0, |state| state.last_seq);
                        DeliveryOutcome::Gap { session_id, cursor }
                    }
                }
                EventSubscriptionMessage::Gap {
                    session_id,
                    last_delivered_seq,
                } => DeliveryOutcome::Gap {
                    session_id,
                    cursor: last_delivered_seq,
                },
                EventSubscriptionMessage::Rewound {
                    session_id,
                    through_seq,
                } => {
                    self.rewind_session(session_id, through_seq);
                    DeliveryOutcome::Applied
                }
            },
            ClientDelivery::ReplayStart {
                session_id,
                generation,
                final_seq,
                rebuild,
                history,
            } => {
                // A rebuild in the display view, newest first or whole,
                // holds its events and folds them with its cut results.
                if rebuild {
                    self.cancel_history_reads(session_id);
                }
                let (staged, last_seq) = if rebuild && history.is_some() {
                    self.awaiting_rebuild.remove(&session_id);
                    (Staged::Held(Vec::new()), 0)
                } else if rebuild {
                    self.awaiting_rebuild.remove(&session_id);
                    let scratch = SessionState {
                        generation,
                        ..SessionState::default()
                    };
                    (Staged::Rebuild(Box::new(scratch)), 0)
                } else if let Some(state) = self.sessions.get(&session_id)
                    && state.generation == generation
                    && !self.awaiting_rebuild.contains(&session_id)
                {
                    (Staged::CatchUp(Vec::new()), state.last_seq)
                } else {
                    self.cancel_history_reads(session_id);
                    self.quarantined_sessions.insert(session_id);
                    return DeliveryOutcome::ReplayFailed { session_id };
                };
                self.replays.insert(
                    session_id,
                    ReplayProgress {
                        generation,
                        final_seq,
                        history,
                        last_seq,
                        staged,
                        deadline: Instant::now() + REPLAY_END_TIMEOUT,
                    },
                );
                DeliveryOutcome::Applied
            }
            ClientDelivery::ReplayEvent {
                session_id,
                generation,
                final_seq,
                event,
            } => {
                let valid = self.replays.get_mut(&session_id).is_some_and(|replay| {
                    if replay.generation != generation || replay.final_seq != final_seq {
                        return false;
                    }
                    // A replay is durable history; live-only output has no
                    // place in it.
                    if event.seq <= replay.last_seq || event.payload.is_transient() {
                        return true;
                    }
                    replay.last_seq = event.seq;
                    match &mut replay.staged {
                        Staged::Rebuild(scratch) => {
                            let event = *event;
                            scratch.last_seq = event.seq;
                            reduce_event_from(
                                scratch,
                                event.session_id,
                                event.run_id,
                                event.seq,
                                event.timestamp,
                                event.origin,
                                event.payload,
                            );
                            scratch.version = scratch.version.wrapping_add(1);
                        }
                        Staged::CatchUp(events) | Staged::Held(events) => {
                            events.push(Replayed::Event(event));
                        }
                    }
                    true
                });
                if !valid {
                    self.abandon_replay(session_id);
                    DeliveryOutcome::ReplayFailed { session_id }
                } else {
                    DeliveryOutcome::Applied
                }
            }
            ClientDelivery::ReplayEnd {
                session_id,
                generation,
                final_seq,
            } => {
                let replay = self.replays.remove(&session_id);
                let valid = replay.as_ref().is_some_and(|replay| {
                    replay.generation == generation
                        && replay.final_seq == final_seq
                        && replay.last_seq == final_seq
                });
                match replay {
                    Some(replay) if valid => match replay.staged {
                        Staged::Held(events) => {
                            let history =
                                replay.history.map(|history| *history).unwrap_or_default();
                            let held = history::HeldHistory::from_window(
                                history.window.unwrap_or_default(),
                                &history.cut,
                                events,
                            );
                            let mut state = held.fold(session_id, generation);
                            state.last_seq = final_seq;
                            self.quarantined_sessions.remove(&session_id);
                            if let Some(previous) = self.sessions.get_mut(&session_id) {
                                state.background_calls =
                                    std::mem::take(&mut previous.background_calls);
                                state.version = previous.version.max(state.version).wrapping_add(1);
                            }
                            self.sessions.insert(session_id, state);
                            self.seed_settings(session_id);
                            self.histories.insert(session_id, held);
                            DeliveryOutcome::Applied
                        }
                        Staged::Rebuild(mut scratch) => {
                            self.histories.remove(&session_id);
                            self.quarantined_sessions.remove(&session_id);
                            // A replay is durable history, not a live run
                            // termination, so it never restores unsent input.
                            scratch.voided_inputs.clear();
                            // Background calls are not in the event log:
                            // the rebuilt projection keeps the ones known.
                            if let Some(previous) = self.sessions.get_mut(&session_id) {
                                scratch.background_calls =
                                    std::mem::take(&mut previous.background_calls);
                            }
                            scratch.version = self
                                .sessions
                                .get(&session_id)
                                .map(|previous| {
                                    previous.version.max(scratch.version).wrapping_add(1)
                                })
                                .unwrap_or(scratch.version);
                            self.sessions.insert(session_id, *scratch);
                            self.seed_settings(session_id);
                            DeliveryOutcome::Applied
                        }
                        Staged::CatchUp(events) => {
                            let Some(state) = self
                                .sessions
                                .get_mut(&session_id)
                                .filter(|state| state.generation == generation)
                            else {
                                return DeliveryOutcome::ReplayFailed { session_id };
                            };
                            self.quarantined_sessions.remove(&session_id);
                            // The display view's catch-up joins the held
                            // history, its cut results marked as a fold
                            // marks them.
                            let cut = replay.history.map(|history| history.cut);
                            if let (Some(held), Some(cut)) =
                                (self.histories.get_mut(&session_id), &cut)
                            {
                                held.extend_catch_up(&events, cut);
                            }
                            let cut_calls = cut
                                .iter()
                                .flatten()
                                .filter_map(|output| {
                                    events.iter().find_map(|replayed| match replayed {
                                        Replayed::Event(event) if event.seq == output.seq => {
                                            match &event.payload {
                                                EventPayload::ToolCallTerminated {
                                                    termination,
                                                } => Some((termination.tool_call_id, *output)),
                                                _ => None,
                                            }
                                        }
                                        _ => None,
                                    })
                                })
                                .collect::<Vec<_>>();
                            catch_up(state, events);
                            for (call, output) in cut_calls {
                                if let Some(tool) = state.tools.get_mut(&call) {
                                    tool.cut = Some(history::CutResult {
                                        seq: output.seq,
                                        bytes: output.bytes,
                                        state: history::CutState::Cut,
                                    });
                                }
                            }
                            DeliveryOutcome::Applied
                        }
                    },
                    _ => DeliveryOutcome::ReplayFailed { session_id },
                }
            }
            ClientDelivery::UnknownEvent {
                event,
                generation,
                replay_final_seq: Some(final_seq),
            } => {
                let session_id = event.session_id;
                let valid = self.replays.get_mut(&session_id).is_some_and(|replay| {
                    if replay.generation != generation || replay.final_seq != final_seq {
                        return false;
                    }
                    if event.seq > replay.last_seq {
                        replay.last_seq = event.seq;
                        match &mut replay.staged {
                            Staged::Rebuild(scratch) => {
                                scratch.last_seq = event.seq;
                                push_unknown_event_row(scratch, &event);
                                scratch.version = scratch.version.wrapping_add(1);
                            }
                            Staged::CatchUp(events) | Staged::Held(events) => {
                                events.push(Replayed::Unknown(event));
                            }
                        }
                    }
                    true
                });
                if valid {
                    DeliveryOutcome::Applied
                } else {
                    self.abandon_replay(session_id);
                    DeliveryOutcome::ReplayFailed { session_id }
                }
            }
            ClientDelivery::UnknownEvent {
                event,
                generation,
                replay_final_seq: None,
            } => {
                if !self.quarantined_sessions.contains(&event.session_id)
                    && !self.awaiting_rebuild.contains(&event.session_id)
                {
                    let known = self.session_settings.get(&event.session_id);
                    let state = self
                        .sessions
                        .entry(event.session_id)
                        .or_insert_with(|| fresh_state(known));
                    if state.generation == generation && event.seq > state.last_seq {
                        state.last_seq = event.seq;
                        push_unknown_event_row(state, &event);
                        state.version = state.version.wrapping_add(1);
                        if let Some(held) = self.histories.get_mut(&event.session_id) {
                            held.hold_unknown(*event);
                        }
                    }
                }
                DeliveryOutcome::Applied
            }
            ClientDelivery::Diagnostic { message } => {
                let timestamp = jiff::Timestamp::now();
                for state in self.sessions.values_mut() {
                    push_event(state, EventLevel::Debug, message.clone(), timestamp);
                }
                DeliveryOutcome::Applied
            }
            ClientDelivery::RecoveryFailed { .. } => DeliveryOutcome::Applied,
            ClientDelivery::Disconnected { error } => {
                // A live transport notification, not a durable log event: wall
                // clock is the only available ordering signal.
                let timestamp = jiff::Timestamp::now();
                for state in self.sessions.values_mut() {
                    push_event(
                        state,
                        EventLevel::Error,
                        format!("connection failed: {error}"),
                        timestamp,
                    );
                }
                DeliveryOutcome::Applied
            }
            ClientDelivery::PluginEvent(_) => DeliveryOutcome::Applied,
            ClientDelivery::McpChanged(changed) => {
                for failure in &changed.failures {
                    self.push_failure_notice(&failure.session_ids, mcp_failure_notice(failure));
                }
                DeliveryOutcome::Applied
            }
            ClientDelivery::RuntimesChanged(changed) => {
                for failure in &changed.failures {
                    self.push_failure_notice(&failure.session_ids, runtime_failure_notice(failure));
                }
                DeliveryOutcome::Applied
            }
            ClientDelivery::BackgroundChanged(changed) => {
                *self
                    .background_changes
                    .entry(changed.session_id)
                    .or_default() += 1;
                if let Some(state) = self.sessions.get_mut(&changed.session_id) {
                    state.background_calls = changed.calls;
                } else if !self.awaiting_rebuild.contains(&changed.session_id) {
                    self.sessions
                        .entry(changed.session_id)
                        .or_default()
                        .background_calls = changed.calls;
                }
                DeliveryOutcome::Applied
            }
            ClientDelivery::RuntimeChanged(_)
            | ClientDelivery::SessionsChanged(_)
            | ClientDelivery::PluginsChanged(_)
            | ClientDelivery::MachinesChanged(_)
            | ClientDelivery::MemoryChanged(_)
            | ClientDelivery::AssetsChanged(_)
            | ClientDelivery::SharesChanged(_)
            | ClientDelivery::UpdateChanged(_)
            | ClientDelivery::StarChanged(_)
            | ClientDelivery::ProjectsChanged(_)
            | ClientDelivery::CronsChanged(_)
            | ClientDelivery::WebhooksChanged(_)
            | ClientDelivery::ForwardsChanged(_)
            | ClientDelivery::FilesOpChanged(_)
            | ClientDelivery::NotificationsChanged(_)
            | ClientDelivery::DaemonStatus(_) => DeliveryOutcome::Applied,
            ClientDelivery::OnboardingChanged(_) => DeliveryOutcome::Applied,
        }
    }

    /// An error row in `session_id`'s transcript for a daemon error the
    /// status line shows: its first line is the error, and the technical
    /// detail stays collapsed behind it until the row is expanded.
    pub fn push_error_details(&mut self, session_id: SessionId, error: &str, detail: &str) {
        if let Some(state) = self.sessions.get_mut(&session_id) {
            push_event(
                state,
                EventLevel::Error,
                format!("{error}\ndetails: {detail}"),
                jiff::Timestamp::now(),
            );
        }
    }

    /// An error row in each of `sessions` this client shows. A connection
    /// failure is a live daemon notification, not a durable event: wall
    /// clock orders it.
    fn push_failure_notice(&mut self, sessions: &[SessionId], text: String) {
        let timestamp = jiff::Timestamp::now();
        for session_id in sessions {
            if let Some(state) = self.sessions.get_mut(session_id) {
                push_event(state, EventLevel::Error, text.clone(), timestamp);
            }
        }
    }

    /// Discard incomplete scratch replays. Their currently visible session
    /// projections remain intact for a full recovery attempt.
    /// Whether a replay is under way, which
    /// [`Self::abandon_timed_out_replays`] may time out.
    #[must_use]
    pub fn has_replays(&self) -> bool {
        !self.replays.is_empty()
    }

    /// How far a client has got with showing `session_id`, while it has
    /// nothing of it to show yet: no projection, or a replay that holds its
    /// events until it ends. `None` once it shows, or after its replay
    /// failed.
    #[must_use]
    pub fn session_loading(&self, session_id: SessionId) -> Option<SessionLoading> {
        if self.quarantined_sessions.contains(&session_id) {
            return None;
        }
        match self.replays.get(&session_id) {
            Some(replay) => match &replay.staged {
                Staged::Rebuild(_) => Some(SessionLoading {
                    read: replay.last_seq,
                    total: Some(replay.final_seq),
                }),
                // Newest first: the count read says how far it got.
                Staged::Held(events) => Some(SessionLoading {
                    read: u64::try_from(events.len()).unwrap_or(u64::MAX),
                    total: None,
                }),
                Staged::CatchUp(_) => None,
            },
            None => (!self.sessions.contains_key(&session_id)).then_some(SessionLoading {
                read: 0,
                total: None,
            }),
        }
    }

    pub fn abandon_timed_out_replays(&mut self) -> Vec<SessionId> {
        let now = Instant::now();
        let expired = self
            .replays
            .iter()
            .filter_map(|(session_id, replay)| (replay.deadline <= now).then_some(*session_id))
            .collect::<Vec<_>>();
        for session_id in &expired {
            self.abandon_replay(*session_id);
        }
        expired
    }

    /// Discard all incomplete scratch replays after a connection closes.
    pub fn abandon_replays(&mut self) -> Vec<SessionId> {
        let sessions = self.replays.keys().copied().collect::<Vec<_>>();
        for session_id in &sessions {
            self.abandon_replay(*session_id);
        }
        sessions
    }

    fn abandon_replay(&mut self, session_id: SessionId) {
        self.cancel_history_reads(session_id);
        self.quarantined_sessions.insert(session_id);
        self.replays.remove(&session_id);
    }

    /// Drain a session's voided inputs for restoration into the composer of
    /// the client whose origin is `own`. Another client's inputs are dropped:
    /// that client restores them. Returns texts in submission order; empty
    /// when nothing is owed.
    pub fn take_voided_inputs(
        &mut self,
        session_id: SessionId,
        own: Option<&cookie_agent_protocol::EventOrigin>,
    ) -> Vec<ComposerInput> {
        let mut restored = Vec::new();
        if let Some(state) = self.sessions.get_mut(&session_id) {
            let mut voided = std::mem::take(&mut state.voided_inputs);
            voided.sort_by_key(|input| input.seq);
            restored.extend(
                voided
                    .into_iter()
                    .filter(|input| input.parked || input.origin.as_ref() == own)
                    .map(|input| input.input),
            );
        }
        restored.extend(self.parked_inputs.remove(&session_id).unwrap_or_default());
        restored
    }

    /// Park this client's input as voided for a session (e.g. a recall
    /// resolved while a different session was being viewed); the UI
    /// restores it on sight.
    pub fn park_voided_input(&mut self, session_id: SessionId, input: ComposerInput) {
        self.parked_inputs
            .entry(session_id)
            .or_default()
            .push(input);
    }

    /// Whether `session_id` holds input this client parked for it.
    #[must_use]
    pub fn has_parked_input(&self, session_id: SessionId) -> bool {
        self.parked_inputs
            .get(&session_id)
            .is_some_and(|parked| !parked.is_empty())
    }

    /// Apply a persisted event. Replayed duplicates are ignored by sequence.
    pub fn apply_event(&mut self, event: StoredEvent) -> bool {
        self.apply_event_for_generation(event, 0)
    }

    pub fn apply_event_for_generation(&mut self, event: StoredEvent, generation: u64) -> bool {
        if self.quarantined_sessions.contains(&event.session_id) {
            return false;
        }
        // The full replay on its way covers it.
        if self.awaiting_rebuild.contains(&event.session_id) {
            return true;
        }
        if event.payload.is_transient() {
            // Live-only output is never stored; treat a record of it as
            // output following the durable tip this view has reached.
            let after_seq = self
                .sessions
                .get(&event.session_id)
                .map_or(0, |state| state.last_seq);
            self.apply_transient_for_generation(
                TransientEvent {
                    session_id: event.session_id,
                    run_id: event.run_id,
                    after_seq,
                    timestamp: event.timestamp,
                    payload: event.payload,
                },
                generation,
            );
            return true;
        }
        let known = self.session_settings.get(&event.session_id);
        let state = self
            .sessions
            .entry(event.session_id)
            .or_insert_with(|| fresh_state(known));
        if state.generation != generation {
            return false;
        }
        if event.seq <= state.last_seq {
            return true;
        }
        if let Some(held) = self.histories.get_mut(&event.session_id) {
            held.hold_live(&event);
        }
        state.last_seq = event.seq;
        reduce_event_from(
            state,
            event.session_id,
            event.run_id,
            event.seq,
            event.timestamp,
            event.origin,
            event.payload,
        );
        state.version = state.version.wrapping_add(1);
        true
    }

    /// Apply live-only stream output. It never advances the cursor and never
    /// asks for a replay: output that does not directly follow the durable
    /// event this view last applied (stale, or ahead of a durable event not
    /// yet seen), or that arrives while a replay is staged, is dropped. The
    /// committed turn or tool result that follows supersedes it either way.
    /// Output for an attempt this view never saw start is ignored too, so a
    /// view attached mid-reply shows the reply from its first live delta on.
    pub fn apply_transient_for_generation(&mut self, event: TransientEvent, generation: u64) {
        // What a run this client asked for waits on belongs to the message
        // in the outbox, not to the session's projection.
        if let EventPayload::RunPreparing {
            client_run_id,
            stage,
        } = event.payload
        {
            self.outbox.preparing(&client_run_id, stage);
            return;
        }
        if self.quarantined_sessions.contains(&event.session_id)
            || self.awaiting_rebuild.contains(&event.session_id)
            || self.replays.contains_key(&event.session_id)
        {
            return;
        }
        let Some(state) = self.sessions.get_mut(&event.session_id) else {
            return;
        };
        if state.generation != generation || state.last_seq != event.after_seq {
            return;
        }
        if let Some(held) = self.histories.get_mut(&event.session_id) {
            held.hold_transient(&event);
        }
        if reduce_transient(state, event.timestamp, event.payload) {
            state.version = state.version.wrapping_add(1);
        }
    }

    /// Apply a message from the event subscription stream. A gap is returned
    /// to allow callers to surface it; the client independently re-subscribes.
    pub fn apply_subscription(&mut self, message: EventSubscriptionMessage) -> Option<u64> {
        self.apply_subscription_for_generation(message, 0)
    }

    pub fn apply_subscription_for_generation(
        &mut self,
        message: EventSubscriptionMessage,
        generation: u64,
    ) -> Option<u64> {
        match message {
            EventSubscriptionMessage::Event { event } => {
                let cursor = self
                    .sessions
                    .get(&event.session_id)
                    .map_or(0, |state| state.last_seq);
                self.apply_event_for_generation(std::sync::Arc::unwrap_or_clone(event), generation)
                    .then_some(())
                    .map_or(Some(cursor), |_| None)
            }
            EventSubscriptionMessage::Transient { event } => {
                self.apply_transient_for_generation(
                    std::sync::Arc::unwrap_or_clone(event),
                    generation,
                );
                None
            }
            EventSubscriptionMessage::Gap {
                last_delivered_seq, ..
            } => Some(last_delivered_seq),
            EventSubscriptionMessage::Rewound {
                session_id,
                through_seq,
            } => {
                self.rewind_session(session_id, through_seq);
                None
            }
        }
    }

    /// A revert cut `session_id`'s log after `through_seq`. The client
    /// follows with a full replay, which rebuilds the projection; until it
    /// starts, the projection stays as it was and the appends that reuse
    /// the cut sequences are left to that replay.
    fn rewind_session(&mut self, session_id: SessionId, _through_seq: u64) {
        if self.sessions.contains_key(&session_id) {
            self.cancel_history_reads(session_id);
            self.awaiting_rebuild.insert(session_id);
        }
    }

    /// Whether [`Self::evict_session`] would let `session_id` go: no
    /// replay staged, and no run or input still owed to its view. A session
    /// with no projection can always go.
    #[must_use]
    pub fn can_evict(&self, session_id: SessionId) -> bool {
        !self.replays.contains_key(&session_id)
            && !self.outbox.holds(session_id)
            && self
                .sessions
                .get(&session_id)
                .is_none_or(SessionState::is_settled)
    }

    /// A new connection counts each session's subscription from its first
    /// generation again, so a projection a replay of the last connection
    /// rebuilt continues on the new one. A session with a replay staged
    /// keeps its generation: that replay is the old connection's.
    pub fn restart_generations(&mut self) {
        for (session_id, state) in &mut self.sessions {
            if !self.replays.contains_key(session_id) {
                state.generation = 0;
            }
        }
    }

    /// Drops `session_id`'s projection once nothing shows it and its
    /// subscription is released, so a client that browses many sessions
    /// does not keep every one it opened. Opening it again replays it from
    /// the start; until then what still arrives for it is dropped. A
    /// session with a replay staged, or with a run or input still owed to
    /// its view, is kept. Returns whether it was dropped.
    pub fn evict_session(&mut self, session_id: SessionId) -> bool {
        if !self.can_evict(session_id) {
            return false;
        }
        self.quarantined_sessions.remove(&session_id);
        self.awaiting_rebuild.insert(session_id);
        self.histories.remove(&session_id);
        self.sessions.remove(&session_id).is_some()
    }

    /// Drop a session projection before a full cursor-zero rebuild.
    ///
    /// A visible projection is never reset while its replay scratch is active
    /// or its session is quarantined; callers receive `false` and must recover
    /// through the staged replay path instead.
    pub fn reset_session(&mut self, session_id: SessionId, generation: u64) -> bool {
        if self.quarantined_sessions.contains(&session_id) || self.replays.contains_key(&session_id)
        {
            return false;
        }
        self.sessions.insert(
            session_id,
            SessionState {
                generation,
                ..SessionState::default()
            },
        );
        self.seed_settings(session_id);
        self.histories.remove(&session_id);
        self.awaiting_rebuild.remove(&session_id);
        true
    }

    /// Replace a session projection with one rebuilt from its durable
    /// history, which must start at the session's creation and advance
    /// strictly; gaps are allowed. An invalid history leaves the existing
    /// projection intact.
    pub fn rebuild_session(
        &mut self,
        session_id: SessionId,
        generation: u64,
        events: Vec<StoredEvent>,
    ) -> bool {
        let mut previous = 0;
        for event in &events {
            if event.session_id != session_id
                || event.seq <= previous
                || (previous == 0 && event.seq != 1)
            {
                return false;
            }
            previous = event.seq;
        }
        if self.quarantined_sessions.contains(&session_id) || self.replays.contains_key(&session_id)
        {
            return false;
        }
        let state = reduce_session_events(session_id, generation, &events);
        self.awaiting_rebuild.remove(&session_id);
        self.histories.remove(&session_id);
        self.sessions.insert(session_id, state);
        self.seed_settings(session_id);
        true
    }

    /// Takes in `meta`, a session's listing: the settings and creation
    /// selection its projection shows, now and when it is built anew.
    /// Returns whether the session's selection moved from the one the store
    /// knew; false the first time.
    pub fn note_session_meta(&mut self, meta: &SessionMeta) -> bool {
        let known = (meta.creation_selection.clone(), (*meta.settings).clone());
        let selection = |(creation, settings): &(RunSelection, SessionMetaSettings)| {
            settings
                .model
                .as_ref()
                .map_or(creation, |model| &model.selection)
                .clone()
        };
        let moved = self
            .session_settings
            .get(&meta.session_id)
            .is_some_and(|before| selection(before) != selection(&known));
        self.session_settings.insert(meta.session_id, known);
        self.seed_settings(meta.session_id);
        moved
    }

    /// [`Self::note_session_meta`] for every session of `tree`.
    pub fn note_session_tree(&mut self, tree: &cookie_agent_protocol::SessionTree) {
        self.note_session_meta(&tree.session);
        for child in &tree.children {
            self.note_session_tree(child);
        }
    }

    /// Gives `session_id`'s projection the settings the store knows.
    fn seed_settings(&mut self, session_id: SessionId) {
        if let (Some(state), Some((creation, settings))) = (
            self.sessions.get_mut(&session_id),
            self.session_settings.get(&session_id),
        ) && (state.creation_selection.as_ref() != Some(creation) || state.settings != *settings)
        {
            state.creation_selection = Some(creation.clone());
            state.settings = settings.clone();
            state.version = state.version.wrapping_add(1);
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod compaction_row_tests;

#[cfg(test)]
#[path = "../../../test-support/golden_history.rs"]
mod golden_history;

/// The error row for an MCP server that is unavailable to a session.
pub(crate) fn mcp_failure_notice(failure: &cookie_agent_protocol::McpServerFailure) -> String {
    match &failure.workspace {
        Some(workspace) => format!(
            "MCP server `{}` ({} runtime at {workspace}) is unavailable: {}",
            failure.server, failure.runtime_id, failure.reason
        ),
        None => format!(
            "MCP server `{}` ({} runtime) is unavailable: {}",
            failure.server, failure.runtime_id, failure.reason
        ),
    }
}

/// The error row for a runtime instance that is unavailable to a session.
pub(crate) fn runtime_failure_notice(failure: &cookie_agent_protocol::RuntimeFailure) -> String {
    match &failure.workspace {
        Some(workspace) => format!(
            "runtime `{}` at {workspace} is unavailable: {}",
            failure.runtime_id, failure.reason
        ),
        None => format!(
            "runtime `{}` is unavailable: {}",
            failure.runtime_id, failure.reason
        ),
    }
}
