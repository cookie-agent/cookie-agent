//! `read_artifact`: pages through output the session tree retained, and
//! through the output of the tree's background calls by job ID, while they
//! run and after (`docs/site/specs/live-tool-output.md`). An image, PDF,
//! audio, or video artifact comes back as the file itself when the turn's
//! model takes it (`docs/site/specs/attachment-handling.md` section 4.2).
//!
//! A base-layer tool: it reads only artifacts stored in the calling session's
//! own tree, and only that tree's background calls, so it needs no permission
//! rule. It is always published and every call is allowed: the tool declares
//! no permission.

use async_trait::async_trait;
use cookie_agent_protocol::{
    ApprovalResourceSource, ArtifactReadTarget, PermissionAction,
    PersistedToolResult as ToolResult, PreparedBindingLifetime, SessionId,
};
use cookie_agent_runtime_api::{
    PreparedExecutor, PreparedTool, SessionToolContext, ToolCall, ToolError, ToolExecutionContext,
    ToolPreparationContext, ToolProvider, ToolSpec, text_tools::LineRequest,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{
    base_presentation, parse_args, prepared_operation, prepared_resource, safe_title, schema,
    tool_error,
};

pub(crate) const TOOL_NAME: &str = "read_artifact";
/// Hex digits of the digest shown in the tool call header.
const DISPLAY_DIGEST_CHARS: usize = 12;

/// The `read_artifact` provider. Without an engine (unit tests) it reads
/// artifacts but no job IDs.
#[derive(Default)]
pub struct ReadArtifactTool {
    engine: Option<crate::Engine>,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct ReadArtifactArgs {
    /// The artifact's lowercase hex SHA-256 digest, as a truncation hint names it, or its first 8 or more digits, as a file label shows them; or the job ID of a call in the background, such as `job_1a2b3c4d`.
    artifact: String,
    /// Named stream of a multi-stream output, such as `stdout`, as a truncation hint names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stream: Option<String>,
    /// For a folder artifact, as a folder label names one: the file to read, by its path in the folder. Omitted, the folder's files are listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    /// The 1-based line to start at; a negative one counts back from the end, so -50 starts at the 50th line from the end. Defaults to 1.
    #[schemars(extend("default" = 1))]
    offset: Option<i64>,
    /// The most lines to return; 0 or less returns as many as fit in one page. Defaults to 2000.
    #[schemars(extend("default" = cookie_agent_runtime_api::text_tools::DEFAULT_LIMIT))]
    limit: Option<i64>,
}

/// What the model reads about `read_artifact`.
const DESCRIPTION: &str = "Read retained tool output by line, as `read` reads a file, or the output of a call running in the background. An image, PDF, audio, or video artifact the model takes comes back as the file itself, as `read` returns one. A truncated result names the artifact (and stream) to read in a `read_artifact` hint, with the 1-based `offset` of the first line it left out: read from there. Elided history names the artifact to read from its first line. `artifact` is the digest a hint names, or its first 8 or more hex digits, or a background call's job ID, such as `job_1a2b3c4d`. Given only a job ID, it returns the call's output so far as its result would show it if it ended now; with a `stream`, `offset`, or `limit`, it pages that output as it stands. Without a `stream`, output with several streams comes back with every stream, each under its `[name]` header; `offset` and `limit` then apply to each stream on its own, so `offset=-50` reads the last 50 lines of each. A job ID keeps reading for a while after the call ends. A folder artifact, as a `[folder …]` label names one, lists its files; `path` reads one of them. Lines come back numbered, `N: text`, counting from 1. `offset` is the 1-based line to start at (default 1), or, when negative, how many lines before the end to start (-50 reads the last 50 lines), and `limit` the most lines to return (default 2000). A line longer than 4 KiB is cut and ends with `... [line truncated: N more bytes]`, and a page stops before it passes the result size limit (about 2 MiB). A page that leaves lines out ends with a note such as `[120 more lines; continue with offset=2001]`: read again from that offset. An offset past the last line of every stream is an error.";

/// The lines a read asks for, in words, for its header: `last 15 lines`,
/// `lines 10–29`, `from line 10`, or `first 25 lines`; `None` for the whole
/// output. A limit of 0 or less, as many as fit, is no limit.
fn line_window(offset: Option<i64>, limit: Option<i64>) -> Option<String> {
    let lines = |count: u64| {
        if count == 1 {
            "1 line".to_owned()
        } else {
            format!("{count} lines")
        }
    };
    let limit = limit.filter(|limit| *limit > 0).map(i64::unsigned_abs);
    match (offset.filter(|offset| *offset != 1 && *offset != 0), limit) {
        (Some(offset), limit) if offset < 0 => {
            let back = offset.unsigned_abs();
            match limit {
                Some(limit) if limit < back => Some(format!(
                    "{} from {} before the end",
                    lines(limit),
                    lines(back)
                )),
                _ => Some(format!("last {}", lines(back))),
            }
        }
        (Some(offset), Some(limit)) => Some(format!(
            "lines {offset}–{}",
            offset.unsigned_abs() + limit - 1
        )),
        (Some(offset), None) => Some(format!("from line {offset}")),
        (None, Some(limit)) => Some(format!("first {}", lines(limit))),
        (None, None) => None,
    }
}

impl ReadArtifactArgs {
    /// Checks the artifact and stream the call names; the executor finds
    /// the artifact a shortened digest names.
    fn check(&self) -> Result<(), ToolError> {
        if !self.is_job() {
            crate::runtime::artifacts::reads::check_artifact_name(&self.artifact)
                .map_err(ToolError::execution)?;
        }
        if let Some(stream) = &self.stream {
            cookie_agent_protocol::validate_tool_stream_name(stream)
                .map_err(ToolError::execution)?;
        }
        Ok(())
    }

    /// Whether the call names a background call's job ID.
    fn is_job(&self) -> bool {
        crate::runtime::background_tasks::is_job_id(&self.artifact)
    }

    /// `<digest>` or `<digest>/<stream>`: the permission resource and policy label.
    fn label(&self) -> String {
        match &self.stream {
            Some(stream) => format!("{}/{stream}", self.artifact),
            None => self.artifact.clone(),
        }
    }
}

/// The artifact as titles and errors name it: the start of its digest,
/// and its stream.
fn shown(artifact: &str, stream: Option<&str>) -> String {
    let digest = &artifact[..artifact.len().min(DISPLAY_DIGEST_CHARS)];
    match stream {
        Some(stream) => format!("{digest}/{stream}"),
        None => digest.to_owned(),
    }
}

impl ReadArtifactTool {
    pub(crate) fn new(engine: crate::Engine) -> Self {
        Self {
            engine: Some(engine),
        }
    }

    #[must_use]
    pub fn spec() -> ToolSpec {
        ToolSpec {
            background: false,
            background_default: false,
            collision: Default::default(),
            output: Default::default(),
            concurrency: cookie_agent_runtime_api::ToolConcurrency::Parallel,
            result_truncation: cookie_agent_runtime_api::ToolResultTruncationPolicy::OptOut,
            name: TOOL_NAME.into(),
            permission_name: None,
            description: DESCRIPTION.into(),
            parameters: schema::<ReadArtifactArgs>(),
        }
    }
}

impl ReadArtifactTool {
    /// The group this provider's tools are announced under when deferred.
    pub const GROUP: cookie_agent_runtime_api::ToolGroup = cookie_agent_runtime_api::ToolGroup::new(
        "artifacts",
        "Tool output too large for the conversation, kept aside and read back by range.",
    );
}

#[async_trait]
impl ToolProvider for ReadArtifactTool {
    fn provider_id(&self) -> &'static str {
        "builtin.read_artifact"
    }

    fn tool_group(&self, _tool: &str) -> Option<cookie_agent_runtime_api::ToolGroup> {
        Some(Self::GROUP)
    }

    fn tools_for_session(&self, _: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok(vec![Self::spec()])
    }

    fn get_permission_name(tool_name: &str) -> Result<Option<&'static str>, ToolError> {
        match tool_name {
            TOOL_NAME => Ok(None),
            _ => Err(ToolError::execution(
                "read_artifact provider received another tool",
            )),
        }
    }

    fn get_permission_resource(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        let permission_name = Self::get_permission_name(name)?;
        let args: ReadArtifactArgs = parse_args(TOOL_NAME, arguments.clone())?;
        args.check()?;
        Ok((permission_name, Some(args.label())))
    }

    fn get_display_argument(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        Self::get_permission_name(name)?;
        let args: ReadArtifactArgs = parse_args(TOOL_NAME, arguments.clone())?;
        args.check()?;
        let mut display = shown(&args.artifact, args.stream.as_deref());
        if let Some(window) = line_window(args.offset, args.limit) {
            display.push_str(" · ");
            display.push_str(&window);
        }
        Ok(display)
    }

    fn presentation(&self, call: &ToolCall) -> cookie_agent_protocol::PreparedPresentation {
        let (Ok(primary), Ok(args)) = (
            self.get_display_argument(&call.name, &call.arguments),
            parse_args::<ReadArtifactArgs>(TOOL_NAME, call.arguments.clone()),
        ) else {
            return cookie_agent_runtime_api::tool_title_only(&call.name);
        };
        let mut entries = vec![("artifact", args.artifact.clone())];
        entries.extend(args.stream.clone().map(|stream| ("stream", stream)));
        entries.extend(args.offset.map(|offset| ("offset", offset.to_string())));
        entries.extend(args.limit.map(|limit| ("limit", limit.to_string())));
        base_presentation(
            &format!(
                "Read artifact {}",
                shown(&args.artifact, args.stream.as_deref())
            ),
            cookie_agent_protocol::ToolHint::FILE_READ,
            &primary,
            entries,
        )
    }

    async fn prepare(
        &self,
        ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        Self::get_permission_name(&call.name)?;
        let mut args: ReadArtifactArgs = parse_args(TOOL_NAME, call.arguments)?;
        args.check()?;
        let request = LineRequest::new(args.offset, args.limit)?;
        // A job ID read with no window asks for the snapshot, so its
        // arguments stay as given.
        let paged = args.offset.is_some() || args.limit.is_some();
        let window = (args.stream.is_some() || paged).then_some(request);
        if !args.is_job() {
            args.offset = Some(request.offset());
            args.limit = Some(
                args.limit
                    .unwrap_or(cookie_agent_runtime_api::text_tools::DEFAULT_LIMIT as i64),
            );
        }
        let label = args.label();
        let binding = serde_json::to_vec(&args).map_err(tool_error)?;
        let resource = prepared_resource(
            PermissionAction::READ,
            "artifact",
            label.as_bytes(),
            &binding,
            PreparedBindingLifetime::RestartStable,
            ApprovalResourceSource::PrimaryOperation,
        )?;
        let operation = prepared_operation(
            TOOL_NAME,
            &args,
            vec![(PermissionAction::READ, "read")],
            vec![resource],
            ctx.session.to_string().as_bytes(),
        )?;
        let normalized = serde_json::to_value(&args).map_err(tool_error)?;
        PreparedTool::new(
            operation,
            normalized,
            None,
            Box::new(ReadArtifactExecutor {
                engine: self.engine.clone(),
                job: args.is_job(),
                artifact: args.artifact.clone(),
                stream: args.stream.clone(),
                path: args.path.clone(),
                request,
                window,
                paged,
                session: ctx.session,
            }),
        )?
        .with_policy_labels(vec![label])
    }
}

struct ReadArtifactExecutor {
    engine: Option<crate::Engine>,
    /// Whether `artifact` is a background call's job ID.
    job: bool,
    /// The digest, or its start, the call names; or a job ID.
    artifact: String,
    stream: Option<String>,
    /// A folder's file to read.
    path: Option<String>,
    request: LineRequest,
    /// The request, when the call gave a stream or window: a job ID read
    /// without one is a snapshot.
    window: Option<LineRequest>,
    /// Whether the call gave an `offset` or a `limit`, which a media file,
    /// read whole, refuses.
    paged: bool,
    session: SessionId,
}

/// `artifact` as a media file, when its content is one
/// (`docs/site/specs/attachment-handling.md` section 4.2): the file itself
/// as the result's attachment when the turn's model takes it, else an
/// error saying why not and what to do instead, naming `transfer` when
/// `offers_transfer`; an error for other binary content too. `None` for
/// text, which pages as lines, and from a host that cannot tell.
async fn read_media(
    context: &ToolExecutionContext,
    artifact: &str,
    shown: &str,
    paged: bool,
    offers_transfer: bool,
) -> Result<Option<ToolResult>, ToolError> {
    use cookie_agent_runtime_api::media::{
        AttachmentGate, gate_attachment, recognize_media_type, validate_attachment,
    };
    let artifacts = &context.artifacts;
    let Some(head) = std::sync::Arc::clone(artifacts)
        .artifact_head(context.session, artifact.to_owned())
        .await?
    else {
        return Ok(None);
    };
    let label = &artifact[..artifact.len().min(8)];
    let size = cookie_agent_protocol::human_bytes(head.total_bytes);
    let Some(mime) = recognize_media_type(&head.head, head.total_bytes) else {
        if std::str::from_utf8(&head.head).is_err_and(|error| error.error_len().is_some()) {
            return Err(ToolError::execution(format!(
                "artifact {label} is binary ({size}), not text. {}",
                work_on_it_elsewhere(None, offers_transfer)
            )));
        }
        return Ok(None);
    };
    let max_bytes = cookie_agent_runtime_api::media::max_tool_attachment_bytes(mime);
    if head.total_bytes > max_bytes {
        return Err(ToolError::resource_limit(format!(
            "artifact {label} is {} {mime} ({size}), larger than the {} a tool attaches. {}",
            article(mime),
            cookie_agent_protocol::human_bytes(max_bytes),
            work_on_it_elsewhere(Some(mime), offers_transfer)
        )));
    }
    let attachment = cookie_agent_protocol::ToolAttachment {
        mime_type: cookie_agent_protocol::MimeType::new(mime).map_err(tool_error)?,
        filename: None,
        byte_length: head.total_bytes,
        sha256: cookie_agent_protocol::Sha256Digest::new(artifact).map_err(tool_error)?,
        reference: cookie_agent_protocol::ArtifactReference {
            uri: format!("artifact://sha256/{artifact}"),
        },
    };
    let turn = &context.turn_context;
    let gate = gate_attachment(&turn.input_media, mime, head.total_bytes);
    if !matches!(
        gate,
        AttachmentGate::AttachToolResult | AttachmentGate::DeliverViaUserTurn
    ) {
        // An image's size, when the file is small enough to read for it.
        let mut about = size.clone();
        if mime.starts_with("image/")
            && head.total_bytes <= cookie_agent_runtime_api::media::MAX_ATTACHMENT_BYTES
            && let Ok(bytes) = std::sync::Arc::clone(artifacts)
                .read_attachment(context.session, attachment.clone())
                .await
            && let Some((width, height)) = image_dimensions(&bytes)
        {
            about = format!("{width}×{height}, {size}");
        }
        let why = match gate {
            AttachmentGate::RejectTooLarge { max_bytes } => format!(
                ", larger than the {} this model takes",
                cookie_agent_protocol::human_bytes(max_bytes)
            ),
            _ => format!(" that this model takes no {} of", plural(mime)),
        };
        return Err(ToolError::execution(format!(
            "artifact {label} is {} {mime} ({about}){why}. {}",
            article(mime),
            work_on_it_elsewhere(Some(mime), offers_transfer)
        )));
    }
    if paged {
        return Err(ToolError::execution(format!(
            "artifact {label} is {} {mime}, which comes back whole: read it without `offset` and \
             `limit`",
            article(mime)
        )));
    }
    let bytes = std::sync::Arc::clone(artifacts)
        .read_attachment(context.session, attachment.clone())
        .await?;
    validate_attachment(mime, std::path::Path::new(""), &bytes)?;
    // The blob already is in the tree's store: the attachment names it,
    // and nothing new is retained.
    let mut result = cookie_agent_runtime_api::media::media_file_result(
        attachment,
        gate,
        safe_title(format!("Read artifact {shown}")),
        None,
    )?;
    result.metadata["artifact"] = serde_json::Value::from(artifact);
    Ok(Some(result))
}

/// What the model can do with a file it cannot read here, `mime` a media
/// type, or `None` for other binary content: copy it to a machine, with
/// `transfer` when the session offers it, and work on it there with
/// command-line tools of its kind.
pub(crate) fn work_on_it_elsewhere(mime: Option<&str>, offers_transfer: bool) -> String {
    let tools = match mime {
        Some(mime) if mime.starts_with("video/") => {
            "`ffmpeg` to extract frames you can `read` as images, and `ffprobe` for its streams"
        }
        Some(mime) if mime.starts_with("audio/") => {
            "`ffprobe` for its streams, and `ffmpeg` to cut or convert it"
        }
        Some("application/pdf") => {
            "`pdftotext` for its text, or `pdftoppm` to render pages you can `read` as images"
        }
        Some(mime) if mime.starts_with("image/") => {
            "ImageMagick `convert` to resize it or convert it to a format this model takes"
        }
        _ => "`file`, `xxd`, or the program that opens it",
    };
    if offers_transfer {
        format!(
            "Use `transfer` to copy it to the machine you work on and inspect it there with \
             command-line tools (for example {tools})."
        )
    } else {
        format!(
            "Copy it to a machine and inspect it there with command-line tools (for example \
             {tools})."
        )
    }
}

/// An image's width and height, as validating it as an upload finds them.
fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    use cookie_agent_protocol::media_sniff::{UploadRejection, validate_upload};
    match validate_upload(bytes) {
        Ok(upload) => upload.image,
        Err(UploadRejection::TooLarge { image, .. }) => image,
        Err(_) => None,
    }
}

/// The article before a media type: "an image/png", "a video/mp4".
fn article(mime: &str) -> &'static str {
    if mime.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    }
}

/// What a model takes none of, for a media type.
fn plural(mime: &str) -> &'static str {
    if mime.starts_with("image/") {
        "images"
    } else if mime == "application/pdf" {
        "PDFs"
    } else if mime.starts_with("audio/") {
        "audio"
    } else if mime.starts_with("video/") {
        "video"
    } else {
        "files"
    }
}

impl ReadArtifactExecutor {
    async fn read_job(self) -> Result<ToolResult, ToolError> {
        let engine = self
            .engine
            .ok_or_else(|| ToolError::execution("job IDs cannot be read here"))?;
        let job = self.artifact;
        let read = engine
            .read_job(self.session, &job, self.stream.clone(), self.window)
            .await?;
        let shown = shown(&job, self.stream.as_deref());
        let display = match &read.page {
            Some(page) => vec![cookie_agent_protocol::Open::Known(
                cookie_agent_runtime_api::display::fit_block(
                    page.excerpt_block(shown.clone(), None),
                    None,
                )?,
            )],
            None => cookie_agent_runtime_api::bounded_tool_display(&read.output),
        };
        let metadata = if let Some(streams) = read.streams {
            serde_json::json!({"job": job, "running": read.running, "streams": streams})
        } else {
            serde_json::json!({
                "job": job,
                "stream": self.stream,
                "running": read.running,
                "offset": read.page.as_ref().map(|page| page.start_line),
                "limit": read.page.as_ref().map(|_| self.request.limit()),
                "total_lines": read.page.as_ref().map(|page| page.total_lines),
                "next_offset": read.page.as_ref().and_then(|page| page.next_offset),
            })
        };
        Ok(ToolResult {
            title: safe_title(format!("Read {shown}")),
            output: read.output,
            display,
            background: None,
            retained_output: None,
            metadata,
            attachments: Vec::new(),
            additional_messages: Vec::new(),
            loaded_tools: Vec::new(),
        })
    }
}

/// A folder artifact's files, one a line, for `read_artifact` without a
/// `path`.
fn folder_files(artifact: &str, manifest: &cookie_agent_protocol::FolderManifest) -> String {
    let mut output = format!(
        "Folder artifact {} ({} files, {}, main {}). Read a file with `path`:",
        &artifact[..artifact.len().min(12)],
        manifest.entries.len(),
        cookie_agent_protocol::human_bytes(manifest.byte_length()),
        manifest.main
    );
    for entry in &manifest.entries {
        output.push_str(&format!(
            "\n  {} ({}, {})",
            entry.path,
            entry.media_type,
            cookie_agent_protocol::human_bytes(entry.byte_length)
        ));
    }
    output
}

#[async_trait]
impl PreparedExecutor for ReadArtifactExecutor {
    async fn execute(
        self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<cookie_agent_runtime_api::ToolCompletion, ToolError> {
        if context.session != self.session {
            return Err(ToolError::operation_changed("session changed"));
        }
        if context.cancellation.is_cancelled() {
            return Err(ToolError::execution("artifact read cancelled"));
        }
        if self.job {
            return self
                .read_job()
                .await
                .map(cookie_agent_runtime_api::ToolCompletion::single);
        }
        let mut artifact = std::sync::Arc::clone(&context.artifacts)
            .resolve_artifact(self.session, self.artifact)
            .await?;
        // A folder lists its files, or reads the one `path` names.
        let folder = match (&self.engine, self.stream.is_none()) {
            (Some(engine), true) => engine.folder_manifest_of(self.session, &artifact).await?,
            _ => None,
        };
        match (folder, &self.path) {
            (Some(manifest), Some(path)) => {
                artifact = manifest
                    .entry(path)
                    .ok_or_else(|| {
                        ToolError::execution(format!("the folder has no file {path:?}"))
                    })?
                    .sha256
                    .clone();
            }
            (Some(manifest), None) => {
                let output = folder_files(&artifact, &manifest);
                return Ok(cookie_agent_runtime_api::ToolCompletion::single(
                    ToolResult {
                        title: safe_title(format!("Read folder {}", &artifact[..12])),
                        display: crate::base_tools::markdown_display(&format!(
                            "```text\n{output}\n```"
                        )),
                        output,
                        background: None,
                        retained_output: None,
                        metadata: serde_json::json!({ "artifact": artifact, "folder": true }),
                        attachments: Vec::new(),
                        additional_messages: Vec::new(),
                        loaded_tools: Vec::new(),
                    },
                ));
            }
            (None, Some(_)) => {
                return Err(ToolError::execution(
                    "`path` names a file of a folder artifact, and this artifact is not one",
                ));
            }
            (None, None) => {}
        }
        let stream = self.stream;
        let target = ArtifactReadTarget::parse(&artifact, stream.as_deref())
            .map_err(ToolError::execution)?;
        let shown = shown(&artifact, stream.as_deref());
        // The session offers `transfer` when its latest model request did,
        // at once or deferred.
        let offers_transfer = self.engine.as_ref().is_some_and(|engine| {
            engine.inner.store.get(self.session).is_ok_and(|session| {
                session
                    .log
                    .last_model_offers_tool(crate::machines_tool::TRANSFER)
            })
        });
        if stream.is_none()
            && let Some(result) =
                read_media(&context, &artifact, &shown, self.paged, offers_transfer).await?
        {
            return Ok(cookie_agent_runtime_api::ToolCompletion::single(result));
        }
        let request = self.request;
        // Only the model tool expands unnamed stream manifests. The client
        // protocol and runtime context keep their single-page read API.
        if stream.is_none()
            && let Some(engine) = self.engine
        {
            use crate::runtime::artifacts::reads;
            if let Some(pages) = reads::read_manifest_pages_async(
                engine.inner.artifacts.clone(),
                self.session,
                target.clone(),
                request,
            )
            .await?
            {
                return Ok(cookie_agent_runtime_api::ToolCompletion::single(
                    ToolResult {
                        title: safe_title(format!("Read artifact {shown}")),
                        display: cookie_agent_runtime_api::bounded_tool_display(&pages.text),
                        output: pages.text,
                        background: None,
                        retained_output: None,
                        metadata: serde_json::json!({"artifact": artifact, "streams": pages.streams, "source": "artifact"}),
                        attachments: Vec::new(),
                        additional_messages: Vec::new(),
                        loaded_tools: Vec::new(),
                    },
                ));
            }
        }
        let read = context.read_artifact(target, request).await?;
        let page = read.page;
        let display = cookie_agent_runtime_api::display::fit_block(
            page.excerpt_block(shown.clone(), None),
            None,
        )?;
        Ok(cookie_agent_runtime_api::ToolCompletion::single(
            ToolResult {
                title: safe_title(format!("Read artifact {shown}")),
                output: page.text_with_continuation(),
                display: vec![cookie_agent_protocol::Open::Known(display)],
                background: None,
                retained_output: None,
                metadata: serde_json::json!({
                    "artifact": artifact,
                    "stream": stream,
                    "offset": page.start_line,
                    "limit": request.limit(),
                    "total_lines": page.total_lines,
                    "next_offset": page.next_offset,
                    "source": read.source,
                }),
                attachments: Vec::new(),
                additional_messages: Vec::new(),
                loaded_tools: Vec::new(),
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_reads_line_window_reads_as_words() {
        use super::line_window;
        assert_eq!(line_window(None, None), None);
        assert_eq!(line_window(Some(1), Some(0)), None);
        assert_eq!(
            line_window(Some(-15), Some(15)).as_deref(),
            Some("last 15 lines")
        );
        assert_eq!(
            line_window(Some(-15), None).as_deref(),
            Some("last 15 lines")
        );
        assert_eq!(
            line_window(Some(-1), Some(2000)).as_deref(),
            Some("last 1 line")
        );
        assert_eq!(
            line_window(Some(-50), Some(10)).as_deref(),
            Some("10 lines from 50 lines before the end")
        );
        assert_eq!(
            line_window(Some(10), Some(20)).as_deref(),
            Some("lines 10–29")
        );
        assert_eq!(line_window(Some(10), None).as_deref(), Some("from line 10"));
        assert_eq!(
            line_window(None, Some(25)).as_deref(),
            Some("first 25 lines")
        );
        assert_eq!(
            line_window(Some(1), Some(1)).as_deref(),
            Some("first 1 line")
        );
    }

    use cookie_agent_protocol::{RunId, ToolCallId};

    use super::*;

    fn context(session: SessionId, run: RunId) -> ToolPreparationContext {
        ToolPreparationContext {
            session,
            run,
            origin: cookie_agent_runtime_api::ToolOrigin::Base,
            turn_context: crate::base_tools::test_turn_context(),
        }
    }

    fn call(arguments: serde_json::Value) -> ToolCall {
        ToolCall {
            id: ToolCallId::new_v7(),
            name: TOOL_NAME.into(),
            arguments,
        }
    }

    #[test]
    fn read_artifact_needs_no_permission() {
        assert_eq!(ReadArtifactTool::spec().permission_name, None);
        assert_eq!(
            ReadArtifactTool::get_permission_name(TOOL_NAME).unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn read_artifact_pages_the_session_trees_artifact_without_retaining_output() {
        let root = tempfile::tempdir().unwrap();
        let producer = crate::testing::tool_execution_context(
            root.path().join("artifacts"),
            crate::base_tools::test_turn_context(),
        )
        .unwrap();
        let artifact = producer
            .retain_validated_attachment("text/plain", None, b"zero\none\ntwo\n")
            .unwrap();
        let reader = crate::testing::tool_execution_context(
            root.path().join("artifacts"),
            crate::base_tools::test_turn_context(),
        )
        .unwrap();
        let digest = artifact.sha256.to_string();
        let tool = ReadArtifactTool::default();
        let args = serde_json::json!({"artifact": digest, "offset": 2, "limit": 1});
        assert_eq!(
            tool.get_permission_resource(TOOL_NAME, &args).unwrap(),
            (None, Some(digest.clone()))
        );
        let prepared = tool
            .prepare(context(reader.session, reader.run), call(args))
            .await
            .unwrap();
        assert_eq!(prepared.policy_labels(), [Some(digest.clone())]);
        let result = prepared.execute_for_test(reader).await.unwrap();
        // Line 2, numbered as `read` numbers it, and where to continue.
        assert_eq!(
            result.output,
            "2: one\n[1 more line; continue with offset=3]"
        );
        assert_eq!(result.metadata["next_offset"], 3);
        assert_eq!(result.metadata["offset"], 2);
        assert_eq!(result.metadata["total_lines"], 3);
        assert_eq!(result.metadata["artifact"], digest);
        assert_eq!(
            result.title.as_str(),
            format!("Read artifact {}", &digest[..DISPLAY_DIGEST_CHARS])
        );
        assert_eq!(
            result.display,
            [cookie_agent_protocol::Open::Known(
                cookie_agent_protocol::DisplayBlock::FileExcerpt {
                    path: digest[..DISPLAY_DIGEST_CHARS].to_owned(),
                    language: None,
                    start_line: 2,
                    lines: vec!["one".into()],
                    total_lines: Some(3),
                    omitted_lines: None,
                    full: None,
                }
            )]
        );
        assert!(result.retained_output.is_none());
    }

    /// Reads `artifact` from line `offset`, at most `limit` lines.
    async fn page(
        root: &std::path::Path,
        digest: &str,
        offset: usize,
        limit: usize,
    ) -> Result<ToolResult, ToolError> {
        let reader = crate::testing::tool_execution_context(
            root.join("artifacts"),
            crate::base_tools::test_turn_context(),
        )
        .unwrap();
        ReadArtifactTool::default()
            .prepare(
                context(reader.session, reader.run),
                call(serde_json::json!({"artifact": digest, "offset": offset, "limit": limit})),
            )
            .await?
            .execute_for_test(reader)
            .await
    }

    #[tokio::test]
    async fn read_artifact_pages_from_line_one_to_the_last_line() {
        let root = tempfile::tempdir().unwrap();
        let producer = crate::testing::tool_execution_context(
            root.path().join("artifacts"),
            crate::base_tools::test_turn_context(),
        )
        .unwrap();
        let long = "x".repeat(cookie_agent_runtime_api::text_tools::MAX_LINE_BYTES + 3);
        let digest = producer
            .retain_validated_attachment("text/plain", None, format!("a\nb\n{long}").as_bytes())
            .unwrap()
            .sha256
            .to_string();
        let first = page(root.path(), &digest, 1, 2).await.unwrap();
        assert_eq!(
            first.output,
            "1: a\n2: b\n[1 more line; continue with offset=3]"
        );
        // The last page cuts its long line as `read` does, and ends there.
        let last = page(root.path(), &digest, 3, 2).await.unwrap();
        assert_eq!(
            last.output,
            format!(
                "3: {}... [line truncated: 3 more bytes]\n",
                "x".repeat(cookie_agent_runtime_api::text_tools::MAX_LINE_BYTES)
            )
        );
        assert!(last.metadata["next_offset"].is_null());
        assert_eq!(
            page(root.path(), &digest, 4, 2)
                .await
                .unwrap_err()
                .message(),
            format!(
                "offset=4 is past the end of artifact {}, which has 3 lines",
                &digest[..DISPLAY_DIGEST_CHARS]
            )
        );
        assert_eq!(
            page(root.path(), &digest, 0, 2)
                .await
                .unwrap_err()
                .message(),
            "offset is 1-based: the first line is offset=1, and offset=-1 the last"
        );
    }

    #[tokio::test]
    async fn read_artifact_rejects_malformed_targets_and_limits() {
        let digest = "a".repeat(64);
        for arguments in [
            serde_json::json!({"artifact": format!("artifact://{digest}")}),
            serde_json::json!({"artifact": format!("sha256/{digest}")}),
            serde_json::json!({"artifact": "A".repeat(64)}),
            serde_json::json!({"artifact": digest, "stream": "../bad"}),
            serde_json::json!({"artifact": digest, "stream": "out/more"}),
            serde_json::json!({"artifact": digest, "offset": 0}),
            serde_json::json!({"artifact": digest, "folder": "x"}),
        ] {
            assert!(
                ReadArtifactTool::default()
                    .prepare(
                        context(SessionId::new_v7(), RunId::new_v7()),
                        call(arguments.clone())
                    )
                    .await
                    .is_err(),
                "{arguments}"
            );
        }
    }

    #[tokio::test]
    async fn read_artifact_normalizes_the_window_as_read_does() {
        let digest = "a".repeat(64);
        let prepared = ReadArtifactTool::default()
            .prepare(
                context(SessionId::new_v7(), RunId::new_v7()),
                call(serde_json::json!({"artifact": digest, "stream": "stdout", "limit": 5_000})),
            )
            .await
            .unwrap();
        // No clamp: the page budget bounds a page, as it does `read`'s.
        assert_eq!(prepared.normalized_arguments()["limit"], 5_000);
        assert_eq!(prepared.normalized_arguments()["offset"], 1);
        assert_eq!(prepared.policy_labels(), [Some(format!("{digest}/stdout"))]);
    }
}
