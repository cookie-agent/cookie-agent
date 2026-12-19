//! Request-side media handling: fitting history's media to the attempt's
//! model, and per-request media limits on outgoing model requests.
//! Recognizing, validating, and gating tool attachments lives in
//! `cookie_agent_runtime_api::media`.

use std::collections::BTreeMap;

use cookie_agent_protocol::{
    InputMedia, MediaKind as CapabilityMediaKind, ModelCapabilities, ModelKey, human_bytes,
    runtime_protocol::{MediaDelivery, ToolInputMedia},
};
use cookie_agent_runtime_api::media::mime_type_matches;

/// Replaces every file part of `history` that `model` cannot take with a
/// placeholder, so a model switch or a fallback to a model without that kind
/// sends a request the model accepts instead of failing it
/// (`docs/site/specs/compatibility-v1.md` section 11.5). `user` is what the
/// model accepts in a user turn, which holds for user input, tool-emitted
/// user messages, and assistant files; `tool` is what it accepts from a
/// tool, of which only what its adapter carries in a tool result counts for
/// a tool result. A part fits when the model accepts its kind and media type
/// within the byte limit.
///
/// The placeholder names the reason, the model, and the file, as one of:
///
/// ```text
/// [image omitted: provider/model does not accept images (screenshot.png, 471 KB)]
/// [image omitted: provider/model does not accept image/webp (screenshot.png, 471 KB)]
/// [image omitted: larger than the 3.8 MB provider/model accepts (screenshot.png, 9.1 MB)]
/// [image omitted: provider/model does not accept images in tool results (screenshot.png, 471 KB)]
/// ```
///
/// A user's file has its label just before it, which
/// [`settle_file_labels`] then ends by whether the file is still there.
///
/// It is a pure function of the history and the model, so a replay of the
/// same history to the same model sends the same request and keeps the
/// cached prompt prefix. It runs before [`elide_excess_media`], which then
/// counts only what fits.
pub(crate) fn fit_media(
    history: &mut [oven_sdk::HistoryTurn],
    model: &ModelKey,
    user: &[InputMedia],
    tool: &[ToolInputMedia],
) {
    let user = user.iter().map(Accepts::of_user).collect::<Vec<_>>();
    let tool_result = tool
        .iter()
        .filter(|media| media.delivery == MediaDelivery::ToolResult)
        .map(Accepts::of_tool)
        .collect::<Vec<_>>();
    visit_media_parts(history, |_, kind, slot| {
        let (file, accepted, in_tool_result) = match &slot {
            MediaSlot::Input(oven_sdk::InputPart::File(file))
            | MediaSlot::Assistant(oven_sdk::AssistantPart::File(file)) => (file, &user, false),
            MediaSlot::Tool(oven_sdk::ContentValue::File(file)) => (file, &tool_result, true),
            _ => return,
        };
        let Some(placeholder) = misfit(file, kind_label(kind), model, accepted, in_tool_result)
        else {
            return;
        };
        match slot {
            MediaSlot::Input(part) => {
                *part = oven_sdk::InputPart::Text(oven_sdk::TextPart::new(placeholder));
            }
            MediaSlot::Assistant(part) => {
                *part = oven_sdk::AssistantPart::Text(oven_sdk::TextPart::new(placeholder));
            }
            MediaSlot::Tool(value) => *value = oven_sdk::ContentValue::Text(placeholder),
        }
    });
    // A user's text file (and any other file of no media kind) goes only to
    // a model that lists it, as an ACP agent does; native models list none,
    // so their label says `read_artifact` returns it.
    for turn in history {
        let oven_sdk::HistoryTurn::User(message) = turn else {
            continue;
        };
        for part in &mut message.content {
            let oven_sdk::InputPart::File(file) = part else {
                continue;
            };
            if capability_media_kind(&file.media_type).is_some() {
                continue;
            }
            let kind = other_kind(&file.media_type);
            if let Some(placeholder) = misfit(file, kind, model, &user, false) {
                *part = oven_sdk::InputPart::Text(oven_sdk::TextPart::new(placeholder));
            }
        }
    }
}

/// What a model takes of one kind, as fitting checks a file against it.
struct Accepts<'a> {
    kind: &'a str,
    mime_types: &'a [String],
    max_bytes: u64,
}

impl<'a> Accepts<'a> {
    fn of_user(media: &'a InputMedia) -> Self {
        Self {
            kind: media.kind.as_str(),
            mime_types: &media.mime_types,
            max_bytes: media.max_bytes,
        }
    }

    fn of_tool(media: &'a ToolInputMedia) -> Self {
        Self {
            kind: media.kind.as_str(),
            mime_types: &media.mime_types,
            max_bytes: media.max_bytes,
        }
    }
}

/// The kind label of a file of no media kind: `text` for text, else
/// `file`, which no model lists.
fn other_kind(media_type: &str) -> &'static str {
    if media_type.starts_with("text/") {
        cookie_agent_protocol::MediaKindLabel::TEXT
    } else {
        "file"
    }
}

/// The kind label a request fits a user file of `media_type` under: its
/// media kind, `text`, or `file`.
pub(crate) fn user_file_kind(media_type: &str) -> &'static str {
    capability_media_kind(media_type).map_or_else(|| other_kind(media_type), kind_label)
}

/// Why `model`, which takes `user` in a user turn, does not take one user
/// file of kind `kind` ([`user_file_kind`]), `media_type`, and `size`: its
/// kind, its media type, or its size, as [`fit_media`] decides; `None` when
/// it takes it.
pub(crate) fn user_file_fit(
    kind: &str,
    media_type: &str,
    size: u64,
    model: &dyn std::fmt::Display,
    user: &[InputMedia],
) -> Option<String> {
    let accepted = user.iter().map(Accepts::of_user).collect::<Vec<_>>();
    misfit_reason(kind, media_type, Some(size), model, &accepted, false)
}

/// What a stored copy of `total` bytes starting with `head` (its first
/// bytes, or all of it) holds, recognized as `artifact.read` recognizes a
/// blob.
pub(crate) fn sniffed_content(head: &[u8], total: u64) -> FileContent {
    use cookie_agent_runtime_api::media::{MEDIA_SNIFF_BYTES, recognize_media_type};
    let head = &head[..head.len().min(MEDIA_SNIFF_BYTES)];
    if let Some(media_type) = recognize_media_type(head, total) {
        FileContent::Media(media_type.to_owned())
    } else if std::str::from_utf8(head).is_err_and(|error| error.error_len().is_some()) {
        FileContent::Binary
    } else {
        FileContent::Text
    }
}

/// Why `model`, which takes `user` in a user turn, gets the user files of
/// one message only by their labels, in order: `None` for a file the request
/// carries, else the reason, as [`fit_media`] and then [`elide_excess_media`]
/// decide for the latest user message (which keeps the first of a kind up
/// to its count). Each file is its kind label ([`user_file_kind`]), media
/// type, and size.
pub(crate) fn user_files_fit(
    files: &[(&str, &str, u64)],
    model: &dyn std::fmt::Display,
    user: &[InputMedia],
) -> Vec<Option<String>> {
    let mut counts = BTreeMap::<&str, u32>::new();
    files
        .iter()
        .map(|(kind, media_type, size)| {
            if let Some(reason) = user_file_fit(kind, media_type, *size, model, user) {
                return Some(reason);
            }
            let max_count = user
                .iter()
                .find(|media| media.kind.as_str() == *kind)
                .map_or(0, |media| media.max_count);
            let count = counts.entry(kind).or_default();
            *count += 1;
            (*count > max_count).then(|| {
                format!(
                    "{model} takes at most {max_count} {} in one request",
                    plural(kind)
                )
            })
        })
        .collect()
}

/// What a request's history says of each user file it labels, by the
/// label's head ([`cookie_agent_protocol::model_text::user_file_label_head`]):
/// what [`settle_file_labels`] decides the label's ending from.
pub(crate) type FileLabels = std::collections::HashMap<String, FileFacts>;

/// A user file as its label's ending needs it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FileFacts {
    pub(crate) byte_length: u64,
    pub(crate) content: FileContent,
}

/// What a user file's stored copy holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FileContent {
    /// The copy is missing or damaged.
    Missing,
    /// UTF-8 text, which `read_artifact` pages.
    Text,
    /// A media file of this type.
    Media(String),
    /// Anything else.
    Binary,
}

/// The tools of a request that can do something with a file its user
/// message does not carry.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FileTools {
    pub(crate) read_artifact: bool,
    pub(crate) transfer: bool,
}

impl FileTools {
    /// The tools `request` offers, at once or deferred.
    pub(crate) fn of(request: &oven_sdk::Request) -> Self {
        let offers = |name: &str| request.tools.iter().any(|tool| tool.name == name);
        Self {
            read_artifact: offers(crate::base_tools::READ_ARTIFACT),
            transfer: offers(crate::machines_tool::TRANSFER),
        }
    }
}

/// How the label of a file of `facts` ends when the request does not carry
/// the file: `read_artifact` when it returns the file to a model that takes
/// `tool` media from a tool, else `transfer` when the request offers it and
/// there is a copy to send.
pub(crate) fn missing_file_ending(
    facts: &FileFacts,
    tool: &[ToolInputMedia],
    tools: FileTools,
) -> cookie_agent_protocol::model_text::FileLabelEnding {
    use cookie_agent_protocol::model_text::FileLabelEnding;
    if facts.content == FileContent::Missing {
        return FileLabelEnding::OnlyName;
    }
    if returns_file(facts, tool) && tools.read_artifact {
        FileLabelEnding::ReadArtifactReturnsIt
    } else if tools.transfer {
        FileLabelEnding::UseTransfer
    } else {
        FileLabelEnding::OnlyName
    }
}

/// Whether `read_artifact` returns a file of `facts` to a model that takes
/// `tool` media from a tool: text, or media `gate_attachment` lets through.
pub(crate) fn returns_file(facts: &FileFacts, tool: &[ToolInputMedia]) -> bool {
    use cookie_agent_runtime_api::media::{AttachmentGate, gate_attachment};
    match &facts.content {
        FileContent::Missing | FileContent::Binary => false,
        FileContent::Text => true,
        FileContent::Media(mime) => matches!(
            gate_attachment(tool, mime, facts.byte_length),
            AttachmentGate::AttachToolResult | AttachmentGate::DeliverViaUserTurn
        ),
    }
}

/// Ends each user file label of `history` by what the request carries
/// (`docs/site/specs/attachment-handling.md` section 4.1): `included below`
/// when the file follows its label, which holds only once [`fit_media`] and
/// [`elide_excess_media`] have put placeholders in place of the files the
/// model does not get, else what `tools` can do with it
/// ([`missing_file_ending`]). `labels` are the history's labels; a label
/// settles again the same way, so this may run after each fitting.
pub(crate) fn settle_file_labels(
    history: &mut [oven_sdk::HistoryTurn],
    labels: &FileLabels,
    tool: &[ToolInputMedia],
    tools: FileTools,
) {
    use cookie_agent_protocol::model_text::FileLabelEnding;
    if labels.is_empty() {
        return;
    }
    for turn in history {
        let oven_sdk::HistoryTurn::User(message) = turn else {
            continue;
        };
        for index in 0..message.content.len() {
            let included = matches!(
                message.content.get(index + 1),
                Some(oven_sdk::InputPart::File(_))
            );
            let oven_sdk::InputPart::Text(text) = &mut message.content[index] else {
                continue;
            };
            let Some(facts) = text
                .text
                .strip_suffix(']')
                .and_then(|label| label.rsplit_once(" · "))
                .and_then(|(head, _)| labels.get(head).map(|facts| (head, facts)))
            else {
                continue;
            };
            let (head, facts) = facts;
            let ending = if included {
                FileLabelEnding::IncludedBelow
            } else {
                missing_file_ending(facts, tool, tools)
            };
            let settled = format!("{head} · {}]", ending.text());
            if settled != text.text {
                *text = oven_sdk::TextPart::new(settled);
            }
        }
    }
}

/// The placeholder of a file of kind `kind` that `model` does not take,
/// naming why; `None` when it fits.
fn misfit(
    file: &oven_sdk::FilePart,
    kind: &str,
    model: &ModelKey,
    accepted: &[Accepts<'_>],
    in_tool_result: bool,
) -> Option<String> {
    let size = match &file.source {
        oven_sdk::FileSource::Bytes(bytes) => Some(bytes.len() as u64),
        oven_sdk::FileSource::Text(text) => Some(text.len() as u64),
        oven_sdk::FileSource::Url(_) | oven_sdk::FileSource::ProviderReference { .. } => None,
    };
    let reason = misfit_reason(
        kind,
        &file.media_type,
        size,
        model,
        accepted,
        in_tool_result,
    )?;
    let about = match (file.filename.as_deref(), size) {
        (Some(name), Some(size)) => format!(" ({name}, {})", human_bytes(size)),
        (Some(name), None) => format!(" ({name})"),
        (None, Some(size)) => format!(" ({})", human_bytes(size)),
        (None, None) => String::new(),
    };
    let label = match kind {
        cookie_agent_protocol::MediaKindLabel::PDF => "PDF",
        kind => kind,
    };
    Some(format!("[{label} omitted: {reason}{about}]"))
}

/// Why a file of kind `kind`, `media_type`, and `size` does not fit what
/// `model` takes (`accepted`): its kind, its media type, or its size;
/// `None` when it fits.
fn misfit_reason(
    kind: &str,
    media_type: &str,
    size: Option<u64>,
    model: &dyn std::fmt::Display,
    accepted: &[Accepts<'_>],
    in_tool_result: bool,
) -> Option<String> {
    Some(match accepted.iter().find(|of| of.kind == kind) {
        None if in_tool_result => {
            format!("{model} does not accept {} in tool results", plural(kind))
        }
        None => format!("{model} does not accept {}", plural(kind)),
        Some(of)
            if !of
                .mime_types
                .iter()
                .any(|accepted| mime_type_matches(accepted, media_type)) =>
        {
            format!("{model} does not accept {media_type}")
        }
        Some(of) if size.is_some_and(|size| size > of.max_bytes) => {
            format!(
                "larger than the {} {model} accepts",
                human_bytes(of.max_bytes)
            )
        }
        Some(_) => return None,
    })
}

const fn kind_label(kind: CapabilityMediaKind) -> &'static str {
    match kind {
        CapabilityMediaKind::Image => cookie_agent_protocol::MediaKindLabel::IMAGE,
        CapabilityMediaKind::Audio => cookie_agent_protocol::MediaKindLabel::AUDIO,
        CapabilityMediaKind::Pdf => cookie_agent_protocol::MediaKindLabel::PDF,
        CapabilityMediaKind::Video => cookie_agent_protocol::MediaKindLabel::VIDEO,
    }
}

/// A kind label in the plural, as a reason names it.
pub(crate) fn plural(kind: &str) -> &'static str {
    match kind {
        cookie_agent_protocol::MediaKindLabel::IMAGE => "images",
        cookie_agent_protocol::MediaKindLabel::AUDIO => "audio",
        cookie_agent_protocol::MediaKindLabel::PDF => "PDFs",
        cookie_agent_protocol::MediaKindLabel::VIDEO => "videos",
        cookie_agent_protocol::MediaKindLabel::TEXT => "text files",
        _ => "files",
    }
}

/// The most bytes of images a request carries before its oldest are
/// removed, as the files' sizes add up (`docs/site/specs/image-limits.md`):
/// 24 MiB of base64, under the 32 MiB Anthropic takes in a request.
pub(crate) const IMAGE_BYTES_LIMIT: u64 = 18 * 1024 * 1024;
/// How many bytes of the oldest images go at a time once over
/// [`IMAGE_BYTES_LIMIT`], so the boundary moves only once per this much
/// added: to about 11 MiB, as opencode keeps 15 MiB of base64 of 25.
const IMAGE_BYTES_STEP: u64 = 7 * 1024 * 1024;

/// What a model's refusals taught about the images its requests may carry
/// (`image_limit_learned` records); `None` where nothing was learned.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ImageLimits {
    pub(crate) max_count: Option<u32>,
    pub(crate) max_bytes: Option<u64>,
}

impl ImageLimits {
    /// The tighter of `self` and `other`, limit by limit.
    #[must_use]
    pub(crate) fn tighter(self, other: Self) -> Self {
        let min = |a: Option<u64>, b: Option<u64>| match (a, b) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        Self {
            max_count: min(
                self.max_count.map(u64::from),
                other.max_count.map(u64::from),
            )
            .map(|count| count as u32),
            max_bytes: min(self.max_bytes, other.max_bytes),
        }
    }

    /// What `model` learned in `events` (its provider and model; any
    /// selection of them).
    pub(crate) fn learned<'a>(
        events: impl IntoIterator<Item = &'a cookie_agent_protocol::StoredEvent>,
        model: &cookie_agent_protocol::ResolvedModelRef,
    ) -> Self {
        events
            .into_iter()
            .filter_map(|event| match &event.payload {
                cookie_agent_protocol::EventPayload::ImageLimitLearned {
                    resolved_model,
                    max_count,
                    max_bytes,
                    ..
                } if resolved_model.provider_id == model.provider_id
                    && resolved_model.model_id == model.model_id =>
                {
                    Some(Self {
                        max_count: *max_count,
                        max_bytes: *max_bytes,
                    })
                }
                _ => None,
            })
            .fold(Self::default(), Self::tighter)
    }
}

/// How many images `history` carries, and how many bytes of them.
pub(crate) fn image_load(history: &mut [oven_sdk::HistoryTurn]) -> (u32, u64) {
    let mut load = (0_u32, 0_u64);
    visit_media_parts(history, |_, kind, slot| {
        if kind == CapabilityMediaKind::Image {
            load.0 = load.0.saturating_add(1);
            load.1 = load.1.saturating_add(slot_bytes(&slot));
        }
    });
    load
}

/// The limit a model's refusal of a request carrying `sent` images (their
/// count and bytes) teaches, when the refusal was for its images
/// (`docs/site/specs/image-limits.md`): too many, which takes the number
/// the refusal names before "images" (or after "max"), else half of those
/// sent; or a request too large (HTTP 413, or a refusal naming the
/// request's size), which takes three fifths of the bytes sent. Anthropic's
/// stricter size for each image of a request of more than 20 teaches 20.
/// `None` for any other refusal, and for one about a single image's size,
/// which removing older images does not mend.
pub(crate) fn image_limit_from_error(
    error: &oven_sdk::ModelError,
    (count, bytes): (u32, u64),
) -> Option<ImageLimits> {
    let refusal = matches!(
        error.kind,
        oven_sdk::ModelErrorKind::InvalidRequest
            | oven_sdk::ModelErrorKind::ContextLength
            | oven_sdk::ModelErrorKind::Unsupported
    ) || error.diagnostics.http_status == Some(413);
    if count == 0 || !refusal {
        return None;
    }
    // The provider's own words are in its response body, when it sent one;
    // the message then only says the request failed.
    let message = error
        .diagnostics
        .sanitized_body
        .as_ref()
        .map(oven_sdk::SanitizedBody::text)
        .filter(|body| !body.trim().is_empty())
        .unwrap_or(&error.message)
        .to_lowercase();
    let vendor = error
        .diagnostics
        .vendor_code
        .as_deref()
        .unwrap_or_default()
        .to_lowercase();
    let words = message
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
        .collect::<Vec<_>>();
    let is_image = |word: &str| word.starts_with("image");
    let mentions_images = words.iter().any(|word| is_image(word));
    let number = |word: &str| -> Option<u32> {
        (!word.is_empty() && word.chars().all(|c| c.is_ascii_digit() || c == ','))
            .then(|| word.replace(',', "").parse().ok())
            .flatten()
            .filter(|number| *number > 0)
    };
    let half = || ImageLimits {
        max_count: Some((count / 2).max(1)),
        max_bytes: None,
    };
    let at_most = |limit: u32| ImageLimits {
        max_count: Some(limit),
        max_bytes: None,
    };
    if message.contains("many-image") {
        return (count > 20).then(|| at_most(20));
    }
    // A number followed, within two words, by "image(s)": "at most 10 input
    // images", "exceeds 20 images".
    let before_images = words.iter().enumerate().find_map(|(index, word)| {
        let limit = number(word)?;
        words[index + 1..]
            .iter()
            .take(2)
            .any(|next| is_image(next))
            .then_some(limit)
    });
    // A number just after "max", "maximum", or "limit" (and "is" or "of"):
    // "too many images; max is 600".
    let after_max = || {
        words.iter().enumerate().find_map(|(index, word)| {
            matches!(*word, "max" | "maximum" | "limit")
                .then(|| {
                    words[index + 1..]
                        .iter()
                        .take(2)
                        .find_map(|next| number(next))
                })
                .flatten()
        })
    };
    let too_many = message.contains("too many") || message.contains("count");
    if mentions_images && (before_images.is_some() || too_many) {
        match before_images.or_else(|| too_many.then(after_max).flatten()) {
            Some(limit) if limit < count => return Some(at_most(limit)),
            // Within the count named: the refusal is for their size.
            Some(_) => {}
            None => return Some(half()),
        }
    }
    let any_word = |matches: fn(&str) -> bool| words.iter().any(|word| matches(word));
    let too_large = error.diagnostics.http_status == Some(413)
        || vendor.contains("too_large")
        || any_word(|word| matches!(word, "request" | "payload" | "total" | "aggregate"))
            && (message.contains("too large")
                || any_word(|word| {
                    word.starts_with("exceed")
                        || matches!(word, "maximum" | "bytes" | "size" | "mib" | "mb")
                }))
            && !any_word(|word| word.starts_with("token"));
    (too_large && bytes > 0).then(|| ImageLimits {
        max_count: None,
        max_bytes: Some((bytes / 5 * 3).max(1)),
    })
}

/// Keeps an outgoing request within what its model takes of each media
/// kind (`docs/site/specs/image-limits.md`), replacing the oldest excess
/// parts with a short placeholder and keeping the newest; returns whether it
/// replaced any. Images stay within [`IMAGE_BYTES_LIMIT`] and what the
/// model's refusals taught (`images`); every other kind within its
/// per-request `max_count`.
///
/// Media accumulates over a long session (screenshots, read PDFs), so the
/// whole history can exceed a limit that each turn respects. The current
/// (latest) user message is elided last: when it alone exceeds a limit,
/// every older part of the kind goes and the message keeps its first parts
/// within it, the rest becoming placeholders whose labels say they were not
/// included (admission no longer refuses them,
/// `docs/site/specs/attachment-handling.md` question Q2b). This is request
/// assembly only; durable history is untouched.
///
/// Elision is a pure function of the history, so replays of the same
/// history produce the same request. To keep the cached prompt prefix
/// stable, the oldest parts go in whole chunks: half the limit of a count,
/// [`IMAGE_BYTES_STEP`] of the bytes, and two fifths of a learned byte
/// limit. Once over a limit, the oldest chunks go until the rest is within
/// it, and later media only appends until the limit is reached again. A
/// chunk of one part would keep the most media but move the elision
/// boundary, and so invalidate the cache from the oldest media part onward,
/// on every request once at the limit.
pub(crate) fn elide_excess_media(
    history: &mut [oven_sdk::HistoryTurn],
    capabilities: &ModelCapabilities,
    images: &ImageLimits,
) -> bool {
    // Per kind, oldest first: each part's size, older parts and the current
    // message's apart.
    let mut parts = BTreeMap::<CapabilityMediaKind, (Vec<u64>, Vec<u64>)>::new();
    visit_media_parts(history, |protected, kind, slot| {
        let (older, current) = parts.entry(kind).or_default();
        if protected { current } else { older }.push(slot_bytes(&slot));
    });
    // Per kind: how many older parts go, and how many of the current
    // message's stay.
    let mut elide = BTreeMap::new();
    for (kind, (older, current)) in &parts {
        let ones = |sizes: &[u64]| vec![1_u64; sizes.len()];
        let mut budgets = Vec::new();
        if *kind == CapabilityMediaKind::Image {
            budgets.push((
                older.clone(),
                current.clone(),
                IMAGE_BYTES_LIMIT,
                IMAGE_BYTES_STEP,
            ));
            if let Some(count) = images.max_count {
                let count = u64::from(count);
                budgets.push((ones(older), ones(current), count, (count / 2).max(1)));
            }
            if let Some(bytes) = images.max_bytes {
                budgets.push((
                    older.clone(),
                    current.clone(),
                    bytes,
                    (bytes / 5 * 2).max(1),
                ));
            }
        } else if let Some(capability) = capabilities.media.get(kind) {
            let count = u64::from(capability.max_count);
            budgets.push((ones(older), ones(current), count, (count / 2).max(1)));
        }
        let plan = budgets
            .iter()
            .map(|(older, current, limit, step)| chunked_elision(older, current, *limit, *step))
            .fold((0, current.len()), |(older, kept), (more, fewer)| {
                (older.max(more), kept.min(fewer))
            });
        if plan != (0, current.len()) {
            elide.insert(*kind, plan);
        }
    }
    if elide.is_empty() {
        return false;
    }
    visit_media_parts(history, |protected, kind, slot| {
        let Some((older, kept)) = elide.get_mut(&kind) else {
            return;
        };
        if protected {
            if *kept > 0 {
                *kept -= 1;
                return;
            }
        } else if *older == 0 {
            return;
        } else {
            *older -= 1;
        }
        let placeholder = if kind == CapabilityMediaKind::Image {
            "[image removed to fit the request; read it again with a tool if you need it]"
                .to_owned()
        } else {
            let label = media_label(kind);
            format!("[{label} omitted: over the model's per-request {label} limit]")
        };
        match slot {
            MediaSlot::Input(part) => {
                *part = oven_sdk::InputPart::Text(oven_sdk::TextPart::new(placeholder));
            }
            MediaSlot::Assistant(part) => {
                *part = oven_sdk::AssistantPart::Text(oven_sdk::TextPart::new(placeholder));
            }
            MediaSlot::Tool(value) => *value = oven_sdk::ContentValue::Text(placeholder),
        }
    });
    true
}

/// How many of the `older` parts go, oldest first, and how many of the
/// `current` message's stay, for parts of these weights to stay within
/// `limit`: the older parts go in whole chunks of at least `step`, the last
/// chunk perhaps less, and the current message's first parts stay while they
/// fit.
fn chunked_elision(older: &[u64], current: &[u64], limit: u64, step: u64) -> (usize, usize) {
    let current_total = current.iter().sum::<u64>();
    if current_total > limit {
        let mut sum = 0;
        let kept = current
            .iter()
            .take_while(|weight| {
                sum += **weight;
                sum <= limit
            })
            .count();
        return (older.len(), kept);
    }
    let mut rest = current_total + older.iter().sum::<u64>();
    if rest <= limit {
        return (0, current.len());
    }
    let mut chunk = 0;
    for (index, weight) in older.iter().enumerate() {
        rest -= weight;
        chunk += weight;
        if chunk >= step || index + 1 == older.len() {
            chunk = 0;
            if rest <= limit {
                return (index + 1, current.len());
            }
        }
    }
    (older.len(), current.len())
}

/// The bytes a media part carries inline; one sent by reference carries
/// none.
fn slot_bytes(slot: &MediaSlot<'_>) -> u64 {
    let file = match slot {
        MediaSlot::Input(oven_sdk::InputPart::File(file))
        | MediaSlot::Assistant(oven_sdk::AssistantPart::File(file))
        | MediaSlot::Tool(oven_sdk::ContentValue::File(file)) => file,
        _ => return 0,
    };
    match &file.source {
        oven_sdk::FileSource::Bytes(bytes) => bytes.len() as u64,
        oven_sdk::FileSource::Text(text) => text.len() as u64,
        oven_sdk::FileSource::Url(_) | oven_sdk::FileSource::ProviderReference { .. } => 0,
    }
}

fn media_label(kind: CapabilityMediaKind) -> &'static str {
    match kind {
        CapabilityMediaKind::Image => "image",
        CapabilityMediaKind::Audio => "audio",
        CapabilityMediaKind::Pdf => "PDF",
        CapabilityMediaKind::Video => "video",
    }
}

enum MediaSlot<'a> {
    Input(&'a mut oven_sdk::InputPart),
    Assistant(&'a mut oven_sdk::AssistantPart),
    Tool(&'a mut oven_sdk::ContentValue),
}

/// Visits media file parts oldest first; `protected` marks parts of the latest user message.
fn visit_media_parts(
    history: &mut [oven_sdk::HistoryTurn],
    mut visit: impl FnMut(bool, CapabilityMediaKind, MediaSlot<'_>),
) {
    let current = history
        .iter()
        .rposition(|turn| matches!(turn, oven_sdk::HistoryTurn::User(_)));
    for (index, turn) in history.iter_mut().enumerate() {
        match turn {
            oven_sdk::HistoryTurn::System(_) => {}
            oven_sdk::HistoryTurn::User(message) => {
                let protected = current == Some(index);
                for part in &mut message.content {
                    let kind = match part {
                        oven_sdk::InputPart::File(file) => capability_media_kind(&file.media_type),
                        _ => None,
                    };
                    if let Some(kind) = kind {
                        visit(protected, kind, MediaSlot::Input(part));
                    }
                }
            }
            oven_sdk::HistoryTurn::Assistant(turn) => {
                for part in &mut turn.message.content {
                    let kind = match part {
                        oven_sdk::AssistantPart::ToolResult(result) => {
                            visit_tool_media(&mut result.content, &mut visit);
                            None
                        }
                        oven_sdk::AssistantPart::File(file) => {
                            capability_media_kind(&file.media_type)
                        }
                        _ => None,
                    };
                    if let Some(kind) = kind {
                        visit(false, kind, MediaSlot::Assistant(part));
                    }
                }
            }
            oven_sdk::HistoryTurn::Tool(message) => {
                for result in &mut message.results {
                    visit_tool_media(&mut result.content, &mut visit);
                }
            }
        }
    }
}

fn visit_tool_media(
    content: &mut oven_sdk::ToolContent,
    visit: &mut impl FnMut(bool, CapabilityMediaKind, MediaSlot<'_>),
) {
    if let oven_sdk::ToolContent::Mixed(values) = content {
        for value in values {
            let kind = match value {
                oven_sdk::ContentValue::File(file) => capability_media_kind(&file.media_type),
                _ => None,
            };
            if let Some(kind) = kind {
                visit(false, kind, MediaSlot::Tool(value));
            }
        }
    }
}

fn capability_media_kind(mime_type: &str) -> Option<CapabilityMediaKind> {
    if mime_type.starts_with("image/") {
        Some(CapabilityMediaKind::Image)
    } else if mime_type == "application/pdf" {
        Some(CapabilityMediaKind::Pdf)
    } else if mime_type.starts_with("audio/") {
        Some(CapabilityMediaKind::Audio)
    } else if mime_type.starts_with("video/") {
        Some(CapabilityMediaKind::Video)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use cookie_agent_protocol::{
        CancellationCapability, MediaCapability, MediaKind, MimeType, Modality, ModelCapabilities,
        ReplayCapability,
    };

    use super::{ImageLimits, elide_excess_media};

    fn capabilities(kind: Option<(MediaKind, &str, u64)>) -> ModelCapabilities {
        let mut media = BTreeMap::new();
        let mut input = std::collections::BTreeSet::from([Modality::Text]);
        if let Some((kind, mime_type, max_bytes)) = kind {
            let modality = match kind {
                MediaKind::Image => Modality::Image,
                MediaKind::Audio => Modality::Audio,
                MediaKind::Pdf => Modality::Pdf,
                MediaKind::Video => Modality::Video,
            };
            input.insert(modality);
            media.insert(
                kind,
                MediaCapability {
                    mime_types: [MimeType::new(mime_type).unwrap()].into_iter().collect(),
                    max_bytes,
                    max_count: 1,
                },
            );
        }
        ModelCapabilities {
            input,
            output: [Modality::Text].into_iter().collect(),
            context_tokens: 8_192,
            output_tokens: 2_048,
            tool_calling: true,
            parallel_tool_calls: false,
            structured_output: false,
            reasoning: false,
            temperature: true,
            top_p: true,
            seed: false,
            native_replay: ReplayCapability::Optional,
            cancellation: CancellationCapability::LocalOnly,
            media,
        }
    }

    fn image(tag: &'static [u8]) -> oven_sdk::FilePart {
        oven_sdk::FilePart::image(
            "image/png",
            oven_sdk::FileSource::Bytes(bytes::Bytes::from_static(tag)),
        )
    }

    fn image_capabilities(max_count: u32) -> ModelCapabilities {
        let mut capabilities = capabilities(Some((MediaKind::Image, "image/png", u64::MAX)));
        capabilities
            .media
            .get_mut(&MediaKind::Image)
            .unwrap()
            .max_count = max_count;
        capabilities
    }

    /// Elides `history`'s images within a learned count of `max_count`.
    fn elide(history: &mut [oven_sdk::HistoryTurn], max_count: u32) -> bool {
        elide_excess_media(
            history,
            &image_capabilities(u32::MAX),
            &ImageLimits {
                max_count: Some(max_count),
                max_bytes: None,
            },
        )
    }

    fn user_images(tags: &[&'static [u8]]) -> oven_sdk::HistoryTurn {
        let mut content = vec![oven_sdk::InputPart::Text(oven_sdk::TextPart::new("look"))];
        content.extend(tags.iter().map(|tag| oven_sdk::InputPart::File(image(tag))));
        oven_sdk::HistoryTurn::user(oven_sdk::UserMessage::new(content))
    }

    fn tool_image(tag: &'static [u8]) -> oven_sdk::HistoryTurn {
        oven_sdk::HistoryTurn::tool(oven_sdk::ToolMessage::new(vec![
            oven_sdk::ToolResultPart::new(
                "call",
                oven_sdk::ToolContent::Mixed(vec![oven_sdk::ContentValue::File(image(tag))]),
            ),
        ]))
    }

    /// Kept image tags oldest first, plus the number of elision placeholders.
    fn summarize(history: &[oven_sdk::HistoryTurn]) -> (Vec<Vec<u8>>, usize) {
        let mut kept = Vec::new();
        let mut placeholders = 0;
        let mut file = |file: &oven_sdk::FilePart| {
            let oven_sdk::FileSource::Bytes(bytes) = &file.source else {
                panic!("inline image");
            };
            kept.push(bytes.to_vec());
        };
        let placeholder = |text: &str| text.starts_with("[image removed to fit the request");
        for turn in history {
            match turn {
                oven_sdk::HistoryTurn::User(message) => {
                    for part in &message.content {
                        match part {
                            oven_sdk::InputPart::File(value) => file(value),
                            oven_sdk::InputPart::Text(text) if placeholder(&text.text) => {
                                placeholders += 1;
                            }
                            _ => {}
                        }
                    }
                }
                oven_sdk::HistoryTurn::Tool(message) => {
                    for result in &message.results {
                        let oven_sdk::ToolContent::Mixed(values) = &result.content else {
                            continue;
                        };
                        for value in values {
                            match value {
                                oven_sdk::ContentValue::File(value) => file(value),
                                oven_sdk::ContentValue::Text(text) if placeholder(text) => {
                                    placeholders += 1;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        (kept, placeholders)
    }

    fn named_image(media_type: &str, tag: &'static [u8], name: &str) -> oven_sdk::FilePart {
        let mut file = oven_sdk::FilePart::image(
            media_type,
            oven_sdk::FileSource::Bytes(bytes::Bytes::from_static(tag)),
        );
        file.filename = Some(name.into());
        file
    }

    fn user_turn(files: Vec<oven_sdk::FilePart>) -> oven_sdk::HistoryTurn {
        let mut content = vec![oven_sdk::InputPart::Text(oven_sdk::TextPart::new("look"))];
        content.extend(files.into_iter().map(oven_sdk::InputPart::File));
        oven_sdk::HistoryTurn::user(oven_sdk::UserMessage::new(content))
    }

    fn texts(history: &[oven_sdk::HistoryTurn]) -> Vec<String> {
        let mut texts = Vec::new();
        for turn in history {
            match turn {
                oven_sdk::HistoryTurn::User(message) => {
                    for part in &message.content {
                        if let oven_sdk::InputPart::Text(text) = part {
                            texts.push(text.text.clone());
                        }
                    }
                }
                oven_sdk::HistoryTurn::Tool(message) => {
                    for result in &message.results {
                        if let oven_sdk::ToolContent::Mixed(values) = &result.content {
                            for value in values {
                                if let oven_sdk::ContentValue::Text(text) = value {
                                    texts.push(text.clone());
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        texts
    }

    fn input_media(
        kind: &str,
        mime_types: &[&str],
        max_bytes: u64,
    ) -> cookie_agent_protocol::InputMedia {
        cookie_agent_protocol::InputMedia {
            kind: cookie_agent_protocol::MediaKindLabel::new(kind).unwrap(),
            mime_types: mime_types.iter().map(|value| (*value).to_owned()).collect(),
            max_bytes,
            max_dimension: None,
            max_pixels: None,
            max_count: 20,
        }
    }

    fn tool_media(
        kind: &str,
        delivery: cookie_agent_protocol::runtime_protocol::MediaDelivery,
    ) -> cookie_agent_protocol::runtime_protocol::ToolInputMedia {
        cookie_agent_protocol::runtime_protocol::ToolInputMedia {
            kind: cookie_agent_protocol::MediaKindLabel::new(kind).unwrap(),
            mime_types: vec!["image/png".into()],
            max_bytes: 1024,
            delivery,
        }
    }

    #[test]
    fn media_a_model_does_not_take_becomes_a_placeholder_naming_why() {
        use cookie_agent_protocol::runtime_protocol::MediaDelivery;
        let model: cookie_agent_protocol::ModelKey = "acme/text-only".parse().unwrap();
        let history =
            vec![
                user_turn(vec![
                    named_image("image/png", b"png bytes", "shot.png"),
                    named_image("image/webp", b"webp", "shot.webp"),
                ]),
                oven_sdk::HistoryTurn::tool(oven_sdk::ToolMessage::new(vec![
                    oven_sdk::ToolResultPart::new(
                        "call",
                        oven_sdk::ToolContent::Mixed(vec![oven_sdk::ContentValue::File(
                            named_image("image/png", b"tool png", "read.png"),
                        )]),
                    ),
                ])),
            ];

        // No images at all.
        let mut fitted = history.clone();
        super::fit_media(&mut fitted, &model, &[], &[]);
        assert_eq!(
            texts(&fitted),
            [
                "look",
                "[image omitted: acme/text-only does not accept images (shot.png, 9 B)]",
                "[image omitted: acme/text-only does not accept images (shot.webp, 4 B)]",
                "[image omitted: acme/text-only does not accept images in tool results (read.png, 8 B)]",
            ]
        );
        // The same history fits to the same request.
        let mut again = history.clone();
        super::fit_media(&mut again, &model, &[], &[]);
        assert_eq!(again, fitted);

        // PNG only, up to 8 bytes, and images only in user turns.
        let mut fitted = history.clone();
        super::fit_media(
            &mut fitted,
            &model,
            &[input_media("image", &["image/png"], 8)],
            &[tool_media("image", MediaDelivery::UserMessage)],
        );
        assert_eq!(
            texts(&fitted),
            [
                "look",
                "[image omitted: larger than the 8 B acme/text-only accepts (shot.png, 9 B)]",
                "[image omitted: acme/text-only does not accept image/webp (shot.webp, 4 B)]",
                "[image omitted: acme/text-only does not accept images in tool results (read.png, 8 B)]",
            ]
        );

        // What fits is left as it is.
        let mut fitted = history.clone();
        super::fit_media(
            &mut fitted,
            &model,
            &[input_media("image", &["image/*"], 1024)],
            &[tool_media("image", MediaDelivery::ToolResult)],
        );
        assert_eq!(fitted, history);
    }

    #[test]
    fn fitting_runs_before_the_count_so_only_media_that_fits_counts() {
        let model: cookie_agent_protocol::ModelKey = "acme/png-only".parse().unwrap();
        let mut history = vec![
            user_turn(vec![named_image("image/webp", b"w", "old.webp")]),
            user_turn(vec![named_image("image/png", b"p", "new.png")]),
        ];
        super::fit_media(
            &mut history,
            &model,
            &[input_media("image", &["image/png"], 1024)],
            &[],
        );
        // One image is left for a limit of one: nothing more is elided.
        elide(&mut history, 1);
        let (kept, placeholders) = summarize(&history);
        assert_eq!(kept, [b"p".to_vec()]);
        assert_eq!(placeholders, 0);
    }

    #[test]
    fn media_within_the_limit_is_left_untouched() {
        let mut history = vec![tool_image(b"a"), user_images(&[b"b"])];
        let original = history.clone();
        elide(&mut history, 2);
        assert_eq!(history, original);
    }

    #[test]
    fn excess_history_media_is_elided_oldest_first_across_tool_results() {
        let mut history = vec![
            user_images(&[b"u1", b"u2"]),
            tool_image(b"t1"),
            tool_image(b"t2"),
            user_images(&[b"u3"]),
            tool_image(b"t3"),
        ];
        let original = history.clone();
        // Six images against a limit of four elide down in steps of two: the two oldest go.
        elide(&mut history, 4);
        let (kept, placeholders) = summarize(&history);
        assert_eq!(
            kept,
            [
                b"t1".to_vec(),
                b"t2".to_vec(),
                b"u3".to_vec(),
                b"t3".to_vec()
            ]
        );
        assert_eq!(placeholders, 2);
        assert_eq!(history.len(), original.len());

        // Eliding an already elided request is a no-op.
        let elided = history.clone();
        elide(&mut history, 4);
        assert_eq!(history, elided);
    }

    #[test]
    fn elision_boundary_moves_in_steps_to_keep_the_cached_prefix_stable() {
        let limit = 4;
        let mut previous_placeholders = 0;
        let mut boundary_moves = 0;
        for total in 5..=12_usize {
            let tags: Vec<&'static [u8]> = [
                b"0" as &'static [u8],
                b"1",
                b"2",
                b"3",
                b"4",
                b"5",
                b"6",
                b"7",
                b"8",
                b"9",
                b"10",
                b"11",
            ][..total]
                .to_vec();
            let mut history = tags.iter().map(|tag| tool_image(tag)).collect::<Vec<_>>();
            history.insert(0, user_images(&[]));
            elide(&mut history, limit);
            let (kept, placeholders) = summarize(&history);
            assert!(kept.len() <= limit as usize && kept.len() > limit as usize / 2);
            assert_eq!(kept.last().unwrap(), tags.last().unwrap());
            if placeholders != previous_placeholders {
                boundary_moves += 1;
            }
            previous_placeholders = placeholders;
        }
        // Eight successive requests, each adding one image, move the boundary only four times.
        assert_eq!(boundary_moves, 4);
    }

    #[test]
    fn current_user_message_media_is_elided_last_keeping_its_first_parts() {
        // Older tool media is elided before anything the latest user message attached.
        let mut history = vec![
            tool_image(b"t1"),
            tool_image(b"t2"),
            user_images(&[b"u1", b"u2"]),
        ];
        elide(&mut history, 2);
        let (kept, placeholders) = summarize(&history);
        assert_eq!(kept, [b"u1".to_vec(), b"u2".to_vec()]);
        assert_eq!(placeholders, 2);

        let mut history = vec![
            user_images(&[b"old"]),
            user_images(&[b"u1", b"u2", b"u3"]),
            tool_image(b"t1"),
        ];
        // The current message alone over the limit keeps its first parts up
        // to it; everything older goes.
        elide(&mut history, 2);
        let (kept, placeholders) = summarize(&history);
        assert_eq!(kept, [b"u1".to_vec(), b"u2".to_vec()]);
        assert_eq!(placeholders, 3);
    }

    fn tool_bytes(size: usize, tag: u8) -> oven_sdk::HistoryTurn {
        let file = oven_sdk::FilePart::image(
            "image/png",
            oven_sdk::FileSource::Bytes(bytes::Bytes::from(vec![tag; size])),
        );
        oven_sdk::HistoryTurn::tool(oven_sdk::ToolMessage::new(vec![
            oven_sdk::ToolResultPart::new(
                "call",
                oven_sdk::ToolContent::Mixed(vec![oven_sdk::ContentValue::File(file)]),
            ),
        ]))
    }

    #[test]
    fn a_models_image_count_does_not_remove_images_but_other_kinds_counts_do() {
        let mut history = vec![tool_image(b"a"), tool_image(b"b"), user_images(&[b"c"])];
        let original = history.clone();
        assert!(!elide_excess_media(
            &mut history,
            &image_capabilities(1),
            &ImageLimits::default()
        ));
        assert_eq!(history, original);

        let pdf = |tag: &'static [u8]| {
            oven_sdk::HistoryTurn::user(oven_sdk::UserMessage::new(vec![
                oven_sdk::InputPart::File(oven_sdk::FilePart {
                    media_type: "application/pdf".into(),
                    filename: None,
                    source: oven_sdk::FileSource::Bytes(bytes::Bytes::from_static(tag)),
                    metadata: None,
                }),
            ]))
        };
        let mut history = vec![pdf(b"a"), pdf(b"b"), pdf(b"c")];
        assert!(elide_excess_media(
            &mut history,
            &capabilities(Some((MediaKind::Pdf, "application/pdf", u64::MAX))),
            &ImageLimits::default()
        ));
        // The two oldest of three go, for a count of one stepped by one.
        assert_eq!(texts(&history).len(), 2);
    }

    #[test]
    fn images_over_the_byte_limit_go_oldest_first_in_chunks_so_the_boundary_rarely_moves() {
        const MIB: usize = 1024 * 1024;
        let mut previous = 0;
        let mut moves = 0;
        for total in 1..=30_u8 {
            let mut history = vec![user_images(&[])];
            history.extend((0..total).map(|tag| tool_bytes(2 * MIB, tag)));
            elide_excess_media(
                &mut history,
                &image_capabilities(u32::MAX),
                &ImageLimits::default(),
            );
            let (kept, removed) = summarize(&history);
            let bytes = kept.iter().map(Vec::len).sum::<usize>() as u64;
            assert!(bytes <= super::IMAGE_BYTES_LIMIT);
            // The newest image always goes.
            assert_eq!(kept.last().unwrap()[0], total - 1);
            if removed != previous {
                moves += 1;
                // Once over, the oldest go down to well under the limit.
                assert!(
                    bytes <= super::IMAGE_BYTES_LIMIT - super::IMAGE_BYTES_STEP + 2 * MIB as u64
                );
            }
            previous = removed;
        }
        // 60 MiB of images, added 2 MiB at a time, move the boundary once
        // per 8 MiB past the limit.
        assert_eq!(moves, 6);
    }

    #[test]
    fn a_learned_byte_limit_removes_more_and_the_tighter_limit_wins() {
        let mut history = vec![
            tool_bytes(10, 0),
            tool_bytes(10, 1),
            tool_bytes(10, 2),
            user_images(&[]),
        ];
        let limits = ImageLimits {
            max_count: Some(10),
            max_bytes: Some(25),
        };
        assert!(elide_excess_media(
            &mut history,
            &image_capabilities(u32::MAX),
            &limits
        ));
        let (kept, removed) = summarize(&history);
        assert_eq!((kept.len(), removed), (2, 1));
        assert_eq!(
            limits.tighter(ImageLimits {
                max_count: Some(4),
                max_bytes: None
            }),
            ImageLimits {
                max_count: Some(4),
                max_bytes: Some(25)
            }
        );
    }

    fn refusal(kind: oven_sdk::ModelErrorKind, message: &str) -> oven_sdk::ModelError {
        oven_sdk::ModelError::new(kind, message)
    }

    #[test]
    fn a_refusal_for_too_many_images_teaches_the_count_it_names_or_half() {
        use oven_sdk::ModelErrorKind::InvalidRequest;
        let count = |message: &str, sent: u32| {
            super::image_limit_from_error(&refusal(InvalidRequest, message), (sent, 1_000))
                .and_then(|limit| limit.max_count)
        };
        assert_eq!(
            count(
                "Bedrock request exceeds 20 images, 5 documents, or 1 video",
                25
            ),
            Some(20)
        );
        assert_eq!(
            count("Azure Chat supports at most 10 input images", 12),
            Some(10)
        );
        assert_eq!(
            count("Google Gemini requests support at most 3,600 images", 4_000),
            Some(3_600)
        );
        assert_eq!(
            count("Too many images in the request; max is 600", 700),
            Some(600)
        );
        assert_eq!(
            count("Vertex image count exceeds configured limit", 30),
            Some(15)
        );
        assert_eq!(
            count(
                "messages.40.content.1.image.source.base64.data: At least one of the image \
                 dimensions exceed max allowed size for many-image requests: 2000 pixels",
                30
            ),
            Some(20)
        );
    }

    #[test]
    fn a_refusal_for_a_request_too_large_teaches_three_fifths_of_the_bytes_sent() {
        use oven_sdk::ModelErrorKind::{ContextLength, InvalidRequest};
        let bytes = |error: oven_sdk::ModelError| {
            super::image_limit_from_error(&error, (5, 1_000)).and_then(|limit| limit.max_bytes)
        };
        assert_eq!(
            bytes(refusal(
                InvalidRequest,
                "Anthropic serialized request exceeds 32 MiB"
            )),
            Some(600)
        );
        assert_eq!(
            bytes(refusal(
                InvalidRequest,
                "Azure Responses inline images must total less than 50 MiB"
            )),
            Some(600)
        );
        assert_eq!(
            bytes(
                refusal(
                    InvalidRequest,
                    "Request exceeds the maximum allowed number of bytes"
                )
                .with_http_status(413)
            ),
            Some(600)
        );
        // Within the count it names, the refusal is for the bytes.
        assert_eq!(
            bytes(refusal(
                InvalidRequest,
                "Cohere accepts at most 20 images and 20 MiB of inline image bytes per request"
            )),
            Some(600)
        );
        // A context too long in tokens is compaction's.
        assert_eq!(
            bytes(refusal(
                ContextLength,
                "prompt is too long: 250000 tokens > 200000 maximum"
            )),
            None
        );
    }

    #[test]
    fn a_refusal_is_read_from_the_providers_body_by_whole_words() {
        use oven_sdk::ModelErrorKind::InvalidRequest;
        let body = |text: &str| {
            refusal(InvalidRequest, "Anthropic request failed")
                .with_vendor_code("invalid_request_error")
                .with_sanitized_body(oven_sdk::SanitizedBody::new(text))
        };
        let learned = |error| super::image_limit_from_error(&error, (5, 1_000));
        assert_eq!(
            learned(body(
                r#"{"error": {"message": "Too many images in the request; max is 1", "type": "invalid_request_error"}}"#
            )),
            Some(ImageLimits {
                max_count: Some(1),
                max_bytes: None
            })
        );
        // One image too large, though "invalid_request_error" holds "request".
        assert_eq!(
            learned(body(
                r#"{"error": {"message": "messages.0.content.1.image.source.base64: image exceeds 5 MB maximum", "type": "invalid_request_error"}}"#
            )),
            None
        );
    }

    #[test]
    fn a_refusal_not_about_the_requests_images_teaches_nothing() {
        use oven_sdk::ModelErrorKind::{InvalidRequest, RateLimited};
        let learned = |error: oven_sdk::ModelError, sent: (u32, u64)| {
            super::image_limit_from_error(&error, sent)
        };
        // One image too large is not mended by removing older ones.
        assert_eq!(
            learned(
                refusal(InvalidRequest, "Anthropic base64 image exceeds 10 MiB"),
                (3, 10)
            ),
            None
        );
        assert_eq!(
            learned(
                refusal(InvalidRequest, "Bedrock inline image exceeds 3.75 MiB"),
                (3, 10)
            ),
            None
        );
        // A request without images, or a refusal of another kind.
        assert_eq!(
            learned(
                refusal(InvalidRequest, "Bedrock request exceeds 20 images"),
                (0, 0)
            ),
            None
        );
        assert_eq!(
            learned(refusal(RateLimited, "too many images"), (30, 10)),
            None
        );
        assert_eq!(
            learned(refusal(InvalidRequest, "tools.0.name: invalid"), (30, 10)),
            None
        );
    }
}
