use std::{
    collections::{HashMap, VecDeque},
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    sync::{Arc, Mutex},
};

use cookie_agent_protocol::{
    ArtifactReadTarget, MAX_TOOL_DELTA_BYTES, PersistedToolResult, RetainedToolOutput,
    RetainedToolStream, SessionId, Sha256Digest, ToolCompletionOutput, ToolOutputChunk,
    ToolOutputDeclaration, ToolOutputManifest,
};
use sha2::{Digest as _, Sha256};

use cookie_agent_runtime_api::text_tools::{
    self, LineRequest, LineWindow, MAX_PAGE_BYTES, NumberedPage,
};

use super::{
    artifacts::{ArtifactRouter, reads},
    blocking_io,
    stream_pages::{StreamInput, StreamPages, read_stream_pages},
};
use crate::{
    ToolCompletion, ToolError, ToolProgress,
    events::OutputHub,
    preview::{self, PreviewLimits},
};
use cookie_agent_protocol::ToolCallId;

/// Tool output capture state owned by [`super::Inner`].
#[derive(Default)]
pub(crate) struct OutputState {
    pub(crate) hubs: Mutex<HashMap<ToolCallId, OutputHub>>,
    pub(crate) captures: Mutex<HashMap<ToolCallId, OutputCapture>>,
    pub(crate) finalized_hubs: Mutex<FinalizedHubs>,
}

/// The finalized hubs kept for a late subscriber's snapshot (a headless run
/// that subscribes once it sees the call start), oldest first, with the
/// output bytes they hold.
#[derive(Default)]
pub(crate) struct FinalizedHubs {
    pub(crate) hubs: VecDeque<(ToolCallId, u64)>,
    pub(crate) bytes: u64,
}

/// Accepted output waits in memory until a channel holds this much, so a
/// tool streaming small chunks costs one blocking write per mebibyte rather
/// than one per chunk. Unit tests write through, chunk by chunk, unless they
/// ask for batching.
const FLUSH_BYTES: usize = if cfg!(test) { 1 } else { 1024 * 1024 };

/// The most of one stream an artifact keeps from its head. A model reads an
/// artifact 2,000 lines a page, so 128 MiB — over a million typical lines — is
/// more than any reader pages through, while a runaway command (`yes`, a
/// binary dumped to stdout) can no longer fill the disk one call at a time.
const MAX_RETAINED_BYTES: u64 = 128 * 1024 * 1024;

/// How much of the output past the limit is kept, as the artifact's last
/// stretch: the end of a long run is where its errors usually are.
const DROPPED_TAIL_BYTES: usize = 1024 * 1024;

#[derive(Debug)]
struct Channel {
    name: Option<String>,
    /// Name of the spill file, created only once the stream outgrows its
    /// preview: output the preview holds whole needs no artifact.
    temporary: String,
    file: Option<File>,
    /// Accepted bytes not yet written to `file`; empty while the stream fits
    /// its preview.
    pending: Vec<u8>,
    /// Bytes written to `file`; `hash` covers exactly these.
    written: u64,
    hash: Sha256,
    bytes: u64,
    newlines: u64,
    ends_with_newline: bool,
    preview: String,
    /// The most recent output, at most twice the preview byte limit.
    tail: String,
    /// Bytes headed for the artifact (written or pending), at most the
    /// capture's retain limit until the stream is closed.
    retained: u64,
    retained_ends_with_newline: bool,
    /// Bytes past the retain limit, and the most recent of them.
    overflowed: u64,
    overflow: String,
    /// Overflowed bytes the artifact lost for good, known once closed.
    dropped: u64,
}

#[derive(Debug)]
struct State {
    channels: Vec<Channel>,
    accepted_deltas: bool,
    finalized: bool,
    error: Option<String>,
    /// What the capture published, once it finalized successfully.
    finished: Option<Arc<FinishedOutput>>,
}

/// A finalized capture's output, kept so a background call's job ID can
/// still be read after the call ends.
#[derive(Debug)]
pub(crate) struct FinishedOutput {
    /// The output the call's result holds.
    pub(crate) rendered: String,
    /// The digest reads name: the single output's artifact, or the
    /// named streams' manifest; `None` when nothing was stored.
    digest: Option<String>,
    /// Each channel's whole text when its preview held all of it.
    whole: Vec<Option<String>>,
}

impl FinishedOutput {
    pub(super) fn artifact_digest(&self) -> Option<&str> {
        self.digest.as_deref()
    }
}

/// A page of a capture's output, read while the call runs or after.
#[derive(Debug)]
pub(crate) struct CapturePage {
    pub(crate) page: cookie_agent_runtime_api::text_tools::NumberedPage,
    /// Whether the output is final: the call has ended.
    pub(crate) finished: bool,
}

/// Where a read of a capture's stream finds its content.
enum LiveSource {
    /// The preview, which holds all of it so far.
    Text(String),
    /// The spill file's first `written` bytes, then what is still to be
    /// written, and what closing an overflowed stream would add.
    Spilled {
        file: Option<(File, u64)>,
        rest: Vec<u8>,
    },
}

impl LiveSource {
    fn feed(&mut self, mut sink: impl FnMut(&[u8])) -> Result<(), ToolError> {
        match self {
            Self::Text(text) => sink(text.as_bytes()),
            Self::Spilled { file, rest } => {
                if let Some((file, written)) = file {
                    file.seek(SeekFrom::Start(0)).map_err(read_error)?;
                    let mut reader = std::io::BufReader::new(Read::by_ref(file).take(*written));
                    loop {
                        let chunk = std::io::BufRead::fill_buf(&mut reader).map_err(read_error)?;
                        if chunk.is_empty() {
                            break;
                        }
                        sink(chunk);
                        let consumed = chunk.len();
                        std::io::BufRead::consume(&mut reader, consumed);
                    }
                }
                sink(rest);
            }
        }
        Ok(())
    }

    fn count_lines(&mut self) -> Result<usize, ToolError> {
        let mut counter = text_tools::LineCounter::default();
        self.feed(|chunk| counter.push(chunk))?;
        Ok(counter.lines())
    }

    fn read_page(&mut self, window: LineWindow, budget: usize) -> Result<NumberedPage, ToolError> {
        let mut pager = text_tools::LinePager::new(window, budget).lossy();
        self.feed(|chunk| pager.push(chunk).expect("a lossy pager takes any bytes"))?;
        Ok(pager.finish().expect("a lossy pager takes any bytes"))
    }
}

fn unavailable(label: &str) -> ToolError {
    ToolError::execution(format!("the output of {label} could not be stored"))
}

fn read_error(error: std::io::Error) -> ToolError {
    ToolError::execution(error.to_string())
}

/// One stream's preview as a result renders it.
struct Section<'a> {
    name: Option<&'a str>,
    head: &'a str,
    tail: &'a str,
    /// Where to read what the preview leaves out; `None` when the preview
    /// holds all of it.
    read_more: Option<String>,
    newlines: u64,
    bytes: u64,
}

/// The output of `sections` as a result shows it: each named stream under
/// its `[name]` heading, its preview cut by a marker naming what was left
/// out and how to read it.
fn render_sections<'a>(sections: impl IntoIterator<Item = Section<'a>>) -> String {
    let mut rendered = String::new();
    for section in sections {
        if let Some(name) = section.name {
            // One blank line between sections, however the last one ended.
            if !rendered.is_empty() {
                rendered.push_str(if rendered.ends_with('\n') {
                    "\n"
                } else {
                    "\n\n"
                });
            }
            rendered.push_str(&format!("[{name}]\n"));
        }
        let Some(read_more) = section.read_more else {
            rendered.push_str(section.head);
            continue;
        };
        rendered.push_str(&preview::render(
            section.head,
            &preview::marker(
                &preview::omitted(section.newlines, section.bytes, section.head, section.tail),
                &read_more,
            ),
            section.tail,
        ));
    }
    rendered
}

#[derive(Debug, Default)]
struct Publication {
    released: bool,
    guard: Option<tokio::sync::OwnedRwLockReadGuard<()>>,
}

#[derive(Debug)]
struct Capture {
    store: Arc<ArtifactRouter>,
    session: SessionId,
    declaration: ToolOutputDeclaration,
    limits: PreviewLimits,
    state: Mutex<State>,
    operations: Arc<tokio::sync::Semaphore>,
    publication: Mutex<Publication>,
    flush_bytes: usize,
    retain_limit: u64,
    dropped_tail: usize,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for channel in std::mem::take(&mut state.channels) {
            let Channel {
                temporary, file, ..
            } = channel;
            if let Some(file) = file {
                drop(file);
                self.store.discard_capture(self.session, &temporary);
            }
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct OutputCapture(Arc<Capture>);

/// A capture together with the hub that publishes its output live: the
/// engine's side of a [`crate::ProgressSink`].
#[derive(Debug)]
struct HubCapture {
    capture: OutputCapture,
    output: OutputHub,
}

#[async_trait::async_trait]
impl cookie_agent_runtime_api::ProgressCapture for HubCapture {
    async fn emit(
        &self,
        progress: ToolProgress,
        display: Option<tokio::sync::mpsc::OwnedPermit<ToolProgress>>,
    ) -> Result<(), ToolError> {
        self.capture
            .emit(progress, self.output.clone(), display)
            .await
    }
}

impl OutputCapture {
    /// A progress sink whose output this capture retains while `output`
    /// publishes it live.
    pub(crate) fn progress_sink(
        &self,
        sender: tokio::sync::mpsc::Sender<ToolProgress>,
        output: OutputHub,
    ) -> crate::ProgressSink {
        crate::ProgressSink::with_capture(
            sender,
            Arc::new(HubCapture {
                capture: self.clone(),
                output,
            }),
        )
    }

    fn session(&self) -> cookie_agent_protocol::SessionId {
        self.0.session
    }

    pub(crate) fn release_publication(&self) {
        let mut publication = self.0.publication.lock().unwrap_or_else(|p| p.into_inner());
        publication.released = true;
        publication.guard.take();
    }

    /// What the capture published, once it finalized successfully.
    pub(crate) fn finished(&self) -> Option<Arc<FinishedOutput>> {
        self.0
            .state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .finished
            .clone()
    }

    /// The output so far, rendered as the call's result would render it if
    /// the call ended now, with read hints that name `job`; once the call
    /// has ended, the output its result holds.
    pub(crate) fn snapshot(&self, job: &str) -> String {
        let state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(finished) = &state.finished {
            return finished.rendered.clone();
        }
        let limits = self.0.limits;
        let previews = state
            .channels
            .iter()
            .map(|channel| {
                if channel.preview.len() as u64 == channel.bytes {
                    (channel.preview.as_str(), "")
                } else {
                    preview::split(
                        &channel.preview,
                        &channel.tail,
                        channel.tail.len() as u64 == channel.bytes,
                        channel.bytes,
                        limits,
                    )
                }
            })
            .collect::<Vec<_>>();
        render_sections(
            state
                .channels
                .iter()
                .zip(&previews)
                .map(|(channel, &(head, tail))| {
                    let truncated = channel.preview.len() as u64 != channel.bytes;
                    Section {
                        name: channel.name.as_deref(),
                        head,
                        tail,
                        read_more: truncated.then(|| {
                            let mut hint = format!("`read_artifact(artifact=\"{job}\"");
                            if let Some(name) = &channel.name {
                                hint.push_str(&format!(", stream=\"{name}\""));
                            }
                            hint.push_str(&format!(", offset={})`", preview::newlines(head) + 1));
                            if channel.overflowed > 0 {
                                hint.push_str(&format!(
                                    "; past the {} capture limit only the last {} is kept",
                                    byte_size(self.0.retain_limit),
                                    byte_size(self.0.dropped_tail as u64)
                                ));
                            }
                            hint
                        }),
                        newlines: channel.newlines,
                        bytes: channel.bytes,
                    }
                }),
        )
    }

    /// The line counts so far, without opening or paging the capture files.
    pub(super) fn live_line_counts(&self) -> Option<String> {
        let state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        (!state.finalized).then(|| {
            super::stream_pages::line_counts(state.channels.iter().map(|channel| {
                let lines =
                    channel.newlines + u64::from(channel.bytes > 0 && !channel.ends_with_newline);
                (
                    channel.name.as_deref(),
                    usize::try_from(lines).unwrap_or(usize::MAX),
                )
            }))
        })
    }

    /// The declared stream names, in order; `None` for single output.
    pub(crate) fn stream_names(&self) -> Vec<Option<String>> {
        self.0.declaration.channels()
    }

    /// A page of `stream`'s output (`None` for single output): what it
    /// holds so far while the call runs, its published output once the
    /// call has ended. Blocks on file reads.
    pub(crate) fn read_page_blocking(
        &self,
        stream: Option<&str>,
        request: LineRequest,
        label: &str,
    ) -> Result<CapturePage, ToolError> {
        let names = self.stream_names();
        let Some(index) = names.iter().position(|name| name.as_deref() == stream) else {
            let declared = names.iter().flatten().cloned().collect::<Vec<_>>();
            return Err(ToolError::execution(match stream {
                Some(stream) if declared.is_empty() => {
                    format!("{label} has a single output: leave out `stream` (not {stream})")
                }
                Some(stream) => format!(
                    "{label} has no stream {stream}; its streams are {}",
                    declared.join(", ")
                ),
                None => format!("name a stream of {label}: {}", declared.join(", ")),
            }));
        };
        let state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        let finished = state.finished.clone();
        let page = if let Some(output) = &finished {
            drop(state);
            if let Some(text) = &output.whole[index] {
                text_tools::page_text(text, request.resolve_text(text), MAX_PAGE_BYTES)
            } else {
                let digest = output.digest.as_deref().ok_or_else(|| unavailable(label))?;
                let target =
                    ArtifactReadTarget::parse(digest, stream).map_err(ToolError::execution)?;
                return Ok(CapturePage {
                    page: reads::read_artifact(&self.0.store, self.session(), &target, request)?
                        .page,
                    finished: true,
                });
            }
        } else {
            if state.finalized {
                return Err(unavailable(label));
            }
            let mut source = self.live_source(&state.channels[index])?;
            drop(state);
            let window = request.resolve_with(|| source.count_lines())?;
            source.read_page(window, MAX_PAGE_BYTES)?
        };
        page.check_in_range(label)?;
        Ok(CapturePage {
            page,
            finished: finished.is_some(),
        })
    }

    /// Snapshot all the sources under one lock, then count and read their
    /// lines after releasing it. A writer can't shift a stream's window
    /// between counting and paging, or finish halfway through the snapshot.
    pub(crate) fn read_streams_blocking(
        &self,
        request: LineRequest,
        label: &str,
    ) -> Result<(StreamPages, bool), ToolError> {
        let state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        let finished = state.finished.clone();
        let sources = if let Some(output) = &finished {
            drop(state);
            if let Some(digest) = &output.digest {
                let target =
                    ArtifactReadTarget::parse(digest, None).map_err(ToolError::execution)?;
                let pages = reads::read_manifest_pages(
                    &self.0.store,
                    self.session(),
                    &target,
                    request,
                    label,
                )?
                .ok_or_else(|| unavailable(label))?;
                return Ok((pages, true));
            }
            self.stream_names()
                .into_iter()
                .zip(&output.whole)
                .map(|(name, text)| {
                    Ok((
                        name,
                        LiveSource::Text(text.clone().ok_or_else(|| unavailable(label))?),
                    ))
                })
                .collect::<Result<Vec<_>, ToolError>>()?
        } else {
            if state.finalized {
                return Err(unavailable(label));
            }
            state
                .channels
                .iter()
                .map(|channel| Ok((channel.name.clone(), self.live_source(channel)?)))
                .collect::<Result<Vec<_>, ToolError>>()?
        };
        let inputs = sources
            .into_iter()
            .map(|(name, mut source)| {
                Ok(StreamInput {
                    name: name.expect("named capture"),
                    total_lines: source.count_lines()?,
                    source: Some(source),
                })
            })
            .collect::<Result<Vec<_>, ToolError>>()?;
        let pages = read_stream_pages(inputs, request, label, |mut source, window, budget| {
            source.read_page(window, budget)
        })?;
        Ok((pages, finished.is_some()))
    }

    /// Collect the bytes a live read needs under the capture lock. The file
    /// length pins the written prefix; writes after this won't affect it.
    fn live_source(&self, channel: &Channel) -> Result<LiveSource, ToolError> {
        if channel.preview.len() as u64 == channel.bytes {
            return Ok(LiveSource::Text(channel.preview.clone()));
        }
        let file = match &channel.file {
            Some(_) => Some((
                self.0
                    .store
                    .open_capture_file(self.session(), &channel.temporary)
                    .map_err(read_error)?,
                channel.written,
            )),
            None => None,
        };
        let mut rest = channel.pending.clone();
        if let Some((_, closing)) = self.overflow_closing(channel) {
            rest.extend_from_slice(closing.as_bytes());
        }
        Ok(LiveSource::Spilled { file, rest })
    }

    /// A capture whose previews keep half of the lines from each end.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) async fn new(
        store: Arc<ArtifactRouter>,
        session: SessionId,
        declaration: ToolOutputDeclaration,
        max_lines: usize,
        max_bytes: usize,
    ) -> Result<Self, ToolError> {
        Self::with_limits(
            store,
            session,
            declaration,
            PreviewLimits::halves(max_lines, max_bytes),
        )
        .await
    }

    pub(crate) async fn with_limits(
        store: Arc<ArtifactRouter>,
        session: SessionId,
        declaration: ToolOutputDeclaration,
        limits: PreviewLimits,
    ) -> Result<Self, ToolError> {
        Self::create(store, session, declaration, limits)
    }

    fn create(
        store: Arc<ArtifactRouter>,
        session: SessionId,
        declaration: ToolOutputDeclaration,
        limits: PreviewLimits,
    ) -> Result<Self, ToolError> {
        declaration.validate().map_err(ToolError::execution)?;
        let names = declaration.channels();
        // Leave room for headings and truthful read hints inside the existing event bound.
        let limits = limits
            .with_byte_ceiling((PersistedToolResult::MAX_OUTPUT_BYTES - 16 * 1024) / names.len());
        let capture = Self(Arc::new(Capture {
            store,
            session,
            declaration,
            limits,
            state: Mutex::new(State {
                channels: Vec::new(),
                accepted_deltas: false,
                finalized: false,
                error: None,
                finished: None,
            }),
            operations: Arc::new(tokio::sync::Semaphore::new(1)),
            publication: Mutex::new(Publication::default()),
            flush_bytes: FLUSH_BYTES,
            retain_limit: MAX_RETAINED_BYTES,
            dropped_tail: DROPPED_TAIL_BYTES,
        }));
        {
            let mut state = capture.0.state.lock().unwrap_or_else(|p| p.into_inner());
            let id = uuid::Uuid::now_v7();
            for (index, name) in names.into_iter().enumerate() {
                state.channels.push(Channel {
                    name,
                    temporary: format!(".capture-{id}-output{index}.tmp"),
                    file: None,
                    pending: Vec::new(),
                    written: 0,
                    hash: Sha256::new(),
                    bytes: 0,
                    newlines: 0,
                    ends_with_newline: false,
                    preview: String::new(),
                    tail: String::new(),
                    retained: 0,
                    retained_ends_with_newline: false,
                    overflowed: 0,
                    overflow: String::new(),
                    dropped: 0,
                });
            }
        }
        Ok(capture)
    }

    /// Batch writes until a channel holds `bytes` (tests only).
    #[cfg(test)]
    pub(crate) fn with_flush_bytes(mut self, bytes: usize) -> Self {
        Arc::get_mut(&mut self.0)
            .expect("a new capture is unshared")
            .flush_bytes = bytes;
        self
    }

    /// Keep at most `limit` bytes of a stream's head and `tail` bytes past
    /// it (tests only).
    #[cfg(test)]
    pub(crate) fn with_retain_limit(mut self, limit: u64, tail: usize) -> Self {
        let capture = Arc::get_mut(&mut self.0).expect("a new capture is unshared");
        capture.retain_limit = limit;
        capture.dropped_tail = tail;
        self
    }

    pub(crate) async fn emit(
        &self,
        mut progress: ToolProgress,
        output: OutputHub,
        permit: Option<tokio::sync::mpsc::OwnedPermit<ToolProgress>>,
    ) -> Result<(), ToolError> {
        let operation = self
            .0
            .operations
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ToolError::execution("output capture closed"))?;
        let writes_output = !progress.output.is_empty();
        // Accepting is a memory copy; only a full buffer costs a blocking write.
        let flush = self.append(&progress.output)?;
        for chunk in &progress.output {
            output.emit(
                cookie_agent_protocol::OutputStream::from_channel(chunk.stream.as_deref()),
                chunk.text.as_bytes(),
            );
        }
        progress.output.clear();
        if let Some(permit) = permit {
            permit.send(progress);
        }
        // Tests also hop for output that needs no write, so a hook can hold
        // the delivery the way a slow write would.
        if !(flush || cfg!(test) && writes_output) {
            return Ok(());
        }
        let capture = self.clone();
        blocking_io::run(move || {
            // The permit travels with the I/O, not its awaiter. Cancellation cannot
            // release it early and let terminal finalization overtake accepted bytes.
            let _operation = operation;
            if flush {
                capture.flush_blocking(capture.0.flush_bytes)?;
            }
            #[cfg(test)]
            capture
                .0
                .store
                .io_test_hook()
                .run("capture_delivery", "")
                .map_err(|error| ToolError::execution(error.to_string()))?;
            Ok(())
        })
        .await?
    }

    /// Accepts `chunks` into memory, reporting whether a channel's buffer is
    /// now due to be written.
    fn append(&self, chunks: &[ToolOutputChunk]) -> Result<bool, ToolError> {
        if chunks.len() > cookie_agent_protocol::MAX_TOOL_STREAMS
            || chunks.iter().map(|chunk| chunk.text.len()).sum::<usize>() > MAX_TOOL_DELTA_BYTES
        {
            return Err(ToolError::resource_limit(
                "tool output delta exceeds 64 KiB or 8 chunks",
            ));
        }
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.finalized {
            return Err(ToolError::operation_changed(
                "tool output already finalized",
            ));
        }
        if let Some(error) = &state.error {
            return Err(ToolError::execution(error.clone()));
        }
        for chunk in chunks {
            if !state
                .channels
                .iter()
                .any(|channel| channel.name == chunk.stream)
            {
                return Err(ToolError::execution(
                    "output chunk references an undeclared stream",
                ));
            }
        }
        if !chunks.is_empty() {
            state.accepted_deltas = true;
        }
        for chunk in chunks {
            let channel = state
                .channels
                .iter_mut()
                .find(|channel| channel.name == chunk.stream)
                .expect("validated channel");
            self.append_channel(channel, &chunk.text);
        }
        Ok(state
            .channels
            .iter()
            .any(|channel| channel.pending.len() >= self.0.flush_bytes))
    }

    fn append_channel(&self, channel: &mut Channel, text: &str) {
        let limits = self.0.limits;
        let preview_lines = usize::try_from(channel.newlines).unwrap_or(usize::MAX);
        let was_whole = channel.preview.len() as u64 == channel.bytes;
        let previewed = channel.preview.len();
        if was_whole && preview_lines < limits.max_lines {
            let mut lines = preview_lines;
            let room = limits.max_bytes.saturating_sub(channel.preview.len());
            let mut end = 0;
            for (offset, character) in text.char_indices() {
                if lines >= limits.max_lines || offset + character.len_utf8() > room {
                    break;
                }
                end = offset + character.len_utf8();
                if character == '\n' {
                    lines += 1;
                }
            }
            channel.preview.push_str(&text[..end]);
        }
        channel.tail.push_str(text);
        if channel.tail.len() > 2 * limits.max_bytes {
            let mut start = channel.tail.len() - limits.max_bytes;
            while !channel.tail.is_char_boundary(start) {
                start += 1;
            }
            channel.tail.drain(..start);
        }
        channel.bytes = channel.bytes.saturating_add(text.len() as u64);
        channel.newlines = channel
            .newlines
            .saturating_add(text.bytes().filter(|byte| *byte == b'\n').count() as u64);
        if !text.is_empty() {
            channel.ends_with_newline = text.ends_with('\n');
        }
        if channel.preview.len() as u64 != channel.bytes {
            if was_whole {
                // The first byte past the preview: from here on the stream
                // needs an artifact holding all of it, from its first byte.
                let head = channel.preview[..previewed].to_owned();
                self.spill(channel, &head);
            }
            self.spill(channel, text);
        }
    }

    /// Queues `text` for the artifact up to the retain limit; past it, only
    /// a rolling tail survives until the stream is closed.
    fn spill(&self, channel: &mut Channel, text: &str) {
        let mut keep = if channel.overflowed > 0 {
            0
        } else {
            usize::try_from(self.0.retain_limit.saturating_sub(channel.retained))
                .unwrap_or(usize::MAX)
                .min(text.len())
        };
        while !text.is_char_boundary(keep) {
            keep -= 1;
        }
        if keep > 0 {
            channel.pending.extend_from_slice(&text.as_bytes()[..keep]);
            channel.retained = channel.retained.saturating_add(keep as u64);
            channel.retained_ends_with_newline = text[..keep].ends_with('\n');
        }
        let rest = &text[keep..];
        if rest.is_empty() {
            return;
        }
        channel.overflowed = channel.overflowed.saturating_add(rest.len() as u64);
        channel.overflow.push_str(rest);
        if channel.overflow.len() > 2 * self.0.dropped_tail {
            let mut start = channel.overflow.len() - self.0.dropped_tail;
            while !channel.overflow.is_char_boundary(start) {
                start += 1;
            }
            channel.overflow.drain(..start);
        }
    }

    /// Ends an overflowed stream's artifact: a marker line saying how much
    /// was dropped, then the kept tail from its first whole line.
    fn close_overflow(&self, channel: &mut Channel) {
        if let Some((dropped, closing)) = self.overflow_closing(channel) {
            channel.dropped = dropped;
            channel.pending.extend_from_slice(closing.as_bytes());
            channel.overflow = String::new();
        }
    }

    /// What closing an overflowed stream appends to its artifact (the
    /// marker line and the kept tail), and the bytes it drops; `None` for
    /// a stream within the retain limit.
    fn overflow_closing(&self, channel: &Channel) -> Option<(u64, String)> {
        if channel.overflowed == 0 {
            return None;
        }
        let mut start = channel.overflow.len().saturating_sub(self.0.dropped_tail);
        while !channel.overflow.is_char_boundary(start) {
            start += 1;
        }
        let at_line_start = if start == 0 && channel.overflowed == channel.overflow.len() as u64 {
            channel.retained_ends_with_newline
        } else {
            start > 0 && channel.overflow.as_bytes()[start - 1] == b'\n'
        };
        if !at_line_start
            && let Some(newline) = channel.overflow[start..].find('\n')
            && start + newline + 1 < channel.overflow.len()
        {
            start += newline + 1;
        }
        let tail = &channel.overflow[start..];
        let dropped = channel.overflowed - tail.len() as u64;
        let marker = format!(
            "{}[… {} bytes not retained: the output passed the {} capture limit]\n",
            if channel.retained_ends_with_newline {
                ""
            } else {
                "\n"
            },
            dropped,
            byte_size(self.0.retain_limit),
        );
        Some((dropped, marker + tail))
    }

    /// Writes out every channel holding at least `threshold` buffered bytes.
    /// A failure latches: the capture accepts nothing more.
    fn flush_blocking(&self, threshold: usize) -> Result<(), ToolError> {
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        let state = &mut *state;
        for channel in &mut state.channels {
            if channel.pending.is_empty() || channel.pending.len() < threshold {
                continue;
            }
            if let Err(error) = self.flush_channel(channel) {
                state.error = Some(error.to_string());
                return Err(error);
            }
        }
        Ok(())
    }

    /// Writes a channel's buffer and folds it into the digest. On failure the
    /// buffer is dropped and the file cut back to what was written before.
    fn flush_channel(&self, channel: &mut Channel) -> Result<(), ToolError> {
        let pending = std::mem::take(&mut channel.pending);
        #[cfg(test)]
        self.0
            .store
            .io_test_hook()
            .run("capture_write", &channel.temporary)
            .map_err(|e| ToolError::execution(e.to_string()))?;
        let file = match &mut channel.file {
            Some(file) => file,
            None => channel.file.insert(
                self.0
                    .store
                    .create_capture_file(self.session(), &channel.temporary)
                    .map_err(|e| ToolError::execution(e.to_string()))?,
            ),
        };
        if let Err(error) = file.write_all(&pending) {
            let _ = file.set_len(channel.written);
            let _ = file.seek(SeekFrom::Start(channel.written));
            return Err(ToolError::execution(format!(
                "tool output capture failed: {error}"
            )));
        }
        channel.hash.update(&pending);
        channel.written = channel.written.saturating_add(pending.len() as u64);
        Ok(())
    }

    pub(crate) async fn finish(
        &self,
        completion: ToolCompletion,
        incomplete: bool,
    ) -> Result<PersistedToolResult, ToolError> {
        let operation = self
            .0
            .operations
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| ToolError::execution("output capture closed"))?;
        let publication = self.0.store.hold(self.session()).await;
        let capture = self.clone();
        blocking_io::run(move || {
            let _operation = operation;
            capture.finish_blocking(completion, incomplete, publication)
        })
        .await?
    }

    fn finish_blocking(
        &self,
        mut completion: ToolCompletion,
        incomplete: bool,
        publication: tokio::sync::OwnedRwLockReadGuard<()>,
    ) -> Result<PersistedToolResult, ToolError> {
        normalize_result(&mut completion.result)?;
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.finalized {
            return Err(ToolError::operation_changed(
                "tool output already finalized",
            ));
        }
        if !incomplete && let Some(error) = &state.error {
            return Err(ToolError::execution(error.clone()));
        }
        let output = match completion.output {
            ToolCompletionOutput::Streamed => None,
            ToolCompletionOutput::Single { text }
                if self.0.declaration == ToolOutputDeclaration::Single =>
            {
                Some(vec![ToolOutputChunk { stream: None, text }])
            }
            ToolCompletionOutput::Named { streams }
                if matches!(self.0.declaration, ToolOutputDeclaration::Named { .. }) =>
            {
                Some(streams)
            }
            _ => {
                return Err(ToolError::execution(
                    "completion output does not match the tool declaration",
                ));
            }
        };
        if let Some(chunks) = output {
            if state.accepted_deltas {
                return Err(ToolError::execution(
                    "streamed completion must finalize instead of resupplying output",
                ));
            }
            let names = chunks
                .iter()
                .map(|chunk| &chunk.stream)
                .collect::<std::collections::HashSet<_>>();
            if names.len() != chunks.len()
                || chunks.len() != state.channels.len()
                || state
                    .channels
                    .iter()
                    .any(|channel| !names.contains(&channel.name))
            {
                return Err(ToolError::execution(
                    "terminal output must supply each declared channel exactly once",
                ));
            }
            for chunk in chunks {
                let channel = state
                    .channels
                    .iter_mut()
                    .find(|channel| channel.name == chunk.stream)
                    .expect("validated channel");
                self.append_channel(channel, &chunk.text);
            }
        }
        for channel in &mut state.channels {
            self.close_overflow(channel);
        }
        drop(state);
        if let Err(error) = self.flush_blocking(0)
            && !incomplete
        {
            return Err(error);
        }
        let mut state = self.0.state.lock().unwrap_or_else(|p| p.into_inner());
        state.finalized = true;
        let mut streams = Vec::new();
        let mut previews = Vec::new();
        // The first declared stream kept as an artifact, as a cut terminal
        // block names its complete output.
        let mut full = None;
        let any_spill = state.channels.iter().any(|channel| channel.file.is_some());
        for channel in &state.channels {
            let truncated = channel.preview.len() as u64 != channel.bytes;
            // With no spill, the result holds everything. Once any stream
            // spills, keep even the streams that fit so the manifest can
            // resolve the whole output.
            let (reference, sha256) = if truncated && channel.file.is_some() {
                let sha256 = format!("{:x}", channel.hash.clone().finalize());
                let reference = self
                    .0
                    .store
                    .commit_capture(self.session(), &channel.temporary, &sha256, channel.written)
                    .map_err(|e| ToolError::execution(e.to_string()))?;
                let sha256 =
                    Sha256Digest::new(sha256).map_err(|e| ToolError::execution(e.to_string()))?;
                if full.is_none() {
                    full = Some(cookie_agent_protocol::ArtifactRef {
                        sha256: sha256.as_str().to_owned(),
                        byte_length: channel.written,
                        media_type: "text/plain".into(),
                        filename: channel.name.clone(),
                        folder: None,
                    });
                }
                (Some(reference), Some(sha256))
            } else if any_spill {
                // If capture I/O failed before this stream spilled, only its
                // preview is guaranteed to survive. Mark that gap in the blob.
                let partial;
                let text = if truncated {
                    partial = format!(
                        "{}\n[… the remaining output could not be stored]\n",
                        channel.preview
                    );
                    &partial
                } else {
                    &channel.preview
                };
                let (reference, sha256) = self
                    .0
                    .store
                    .retain(self.session(), text.as_bytes())
                    .map_err(|e| ToolError::execution(e.to_string()))?;
                (
                    Some(reference),
                    Some(
                        Sha256Digest::new(sha256)
                            .map_err(|e| ToolError::execution(e.to_string()))?,
                    ),
                )
            } else {
                (None, None)
            };
            let preview = if truncated {
                preview::split(
                    &channel.preview,
                    &channel.tail,
                    channel.tail.len() as u64 == channel.bytes,
                    channel.bytes,
                    self.0.limits,
                )
            } else {
                (channel.preview.as_str(), "")
            };
            streams.push(RetainedToolStream {
                name: channel.name.clone(),
                reference,
                sha256,
                byte_length: channel.bytes,
                line_count: channel.newlines
                    + u64::from(channel.bytes > 0 && !channel.ends_with_newline),
                truncated,
                next_offset: truncated.then(|| preview::newlines(preview.0)),
                dropped_bytes: channel.dropped,
            });
            previews.push(preview);
        }
        let (reference, digest) = if self.0.declaration == ToolOutputDeclaration::Single {
            (
                streams[0].reference.clone(),
                streams[0].sha256.as_ref().map(ToString::to_string),
            )
        } else if streams.iter().any(|stream| stream.reference.is_some()) {
            let manifest = serde_json::to_vec(&ToolOutputManifest {
                streams: streams.clone(),
            })
            .map_err(|e| ToolError::execution(e.to_string()))?;
            let (reference, digest) = self
                .0
                .store
                .retain(self.session(), &manifest)
                .map_err(|e| ToolError::execution(e.to_string()))?;
            (Some(reference), Some(digest))
        } else {
            (None, None)
        };
        let mut sections = Vec::new();
        for ((channel, stream), &(head, tail)) in state.channels.iter().zip(&streams).zip(&previews)
        {
            let read_more = match stream.next_offset {
                None => None,
                Some(offset) => Some({
                    let mut read_more = match (&digest, &stream.reference) {
                        (Some(digest), Some(_)) => {
                            ArtifactReadTarget::parse(digest, stream.name.as_deref())
                                .map_err(ToolError::execution)?
                                .read_hint(Some(offset))
                        }
                        _ => "unavailable, the output could not be stored".to_owned(),
                    };
                    if channel.dropped > 0 {
                        read_more.push_str(&format!(
                            "; {} bytes past the {} capture limit were not retained",
                            channel.dropped,
                            byte_size(self.0.retain_limit)
                        ));
                    }
                    read_more
                }),
            };
            sections.push(Section {
                name: channel.name.as_deref(),
                head,
                tail,
                read_more,
                newlines: channel.newlines,
                bytes: channel.bytes,
            });
        }
        let rendered = render_sections(sections);
        completion.result.output = rendered;
        if let Some(full) = full {
            name_full_output(&mut completion.result.display, &full);
        }
        completion.result.retained_output = Some(RetainedToolOutput {
            reference,
            streams,
            incomplete,
        });
        completion
            .result
            .validate()
            .map_err(|e| ToolError::execution(e.to_string()))?;
        let whole = state
            .channels
            .iter()
            .zip(
                &completion
                    .result
                    .retained_output
                    .as_ref()
                    .expect("set above")
                    .streams,
            )
            .map(|(channel, stream)| (!stream.truncated).then(|| channel.preview.clone()))
            .collect();
        state.finished = Some(Arc::new(FinishedOutput {
            rendered: completion.result.output.clone(),
            digest: digest.clone(),
            whole,
        }));
        // A finished capture serves reads from what it published; its
        // buffers are no longer needed.
        for channel in &mut state.channels {
            channel.preview = String::new();
            channel.tail = String::new();
            channel.overflow = String::new();
            channel.pending = Vec::new();
            channel.file = None;
        }
        drop(state);
        let mut pending = self.0.publication.lock().unwrap_or_else(|p| p.into_inner());
        if !pending.released {
            pending.guard = Some(publication);
        }
        Ok(completion.result)
    }
}

/// Names `full`, the call's retained output, on each cut terminal block of
/// `display` that names none, as long as the display still fits its budget.
fn name_full_output(
    display: &mut Vec<cookie_agent_protocol::Open<cookie_agent_protocol::DisplayBlock>>,
    full: &cookie_agent_protocol::ArtifactRef,
) {
    let mut named = display.clone();
    let mut changed = false;
    for block in &mut named {
        if let cookie_agent_protocol::Open::Known(
            block @ cookie_agent_protocol::DisplayBlock::Terminal { full: None, .. },
        ) = block
            && block.is_cut()
        {
            block.set_full(full.clone());
            changed = true;
        }
    }
    if changed && cookie_agent_protocol::validate_display(&named).is_ok() {
        *display = named;
    }
}

/// `bytes` in whole mebibytes when it is one, else in bytes.
fn byte_size(bytes: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    if bytes >= MIB && bytes.is_multiple_of(MIB) {
        format!("{} MiB", bytes / MIB)
    } else {
        format!("{bytes}-byte")
    }
}

fn normalize_result(result: &mut PersistedToolResult) -> Result<(), ToolError> {
    // The background state is the daemon's to record, never a tool's.
    result.background = None;
    result.display = cookie_agent_protocol::fit_result_display(std::mem::take(&mut result.display));
    result
        .validate()
        .map_err(|e| ToolError::execution(e.to_string()))?;
    if !result.output.is_empty() {
        return Err(ToolError::execution(
            "completion must supply output through its typed completion mode",
        ));
    }
    Ok(())
}

pub(crate) fn finish_page(
    mut completion: ToolCompletion,
) -> Result<PersistedToolResult, ToolError> {
    normalize_result(&mut completion.result)?;
    let ToolCompletionOutput::Single { text } = completion.output else {
        return Err(ToolError::execution(
            "self-paginating tools must return a terminal single page",
        ));
    };
    if text.len() > PersistedToolResult::MAX_OUTPUT_BYTES {
        return Err(ToolError::resource_limit(
            "self-paginating output must be within the 2 MiB result limit",
        ));
    }
    completion.result.output = text;
    completion.result.retained_output = None;
    completion
        .result
        .validate()
        .map_err(|e| ToolError::execution(e.to_string()))?;
    Ok(completion.result)
}

#[cfg(test)]
mod tests;
