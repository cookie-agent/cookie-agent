use std::{
    env,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

#[cfg(any(unix, windows))]
use std::ffi::OsString;
#[cfg(windows)]
use std::os::windows::ffi::OsStringExt;
#[cfg(windows)]
use std::sync::OnceLock;

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use async_trait::async_trait;
use cookie_agent_protocol::PersistedToolResult as ToolResult;
use cookie_agent_protocol::{
    DisplayBlock, DisplayDelta, Open, OutputStream, PreparedPresentation, TerminalSanitizer,
    TerminalSegment, TerminalStream, ToolCallId, ToolHint,
};
use cookie_agent_runtime_api::ToolProgress;
use cookie_agent_runtime_api::{
    DetachPoint, PreparedExecutor, PreparedTool, ProgressSink, SessionToolContext, ToolCall,
    ToolError, ToolExecutionContext, ToolPreparationContext, ToolProvider, ToolSpec,
};
#[cfg(windows)]
use process_wrap::tokio::{CommandWrap, JobObject as ProcessJobObject, KillOnDrop};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use tokio::process::Child;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;

use cookie_agent_runtime_api::WorkspaceContext;
use cookie_agent_runtime_api::process_scope::{self, KillReason, ScopeKind};
use cookie_agent_runtime_api::shell_environment::{self, ShellEnvironment};

use crate::{fs_cap, parse_args, schema};

#[derive(Debug)]
pub struct BashTool {
    workspace: PathBuf,
}

#[derive(Debug, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
struct BashArgs {
    /// The command to run with bash in the working directory.
    command: String,
    /// Milliseconds before the command is killed; 0 or less never times out.
    #[serde(default = "default_timeout")]
    timeout: i64,
}

fn default_timeout() -> i64 {
    120_000
}

struct BashExecutor {
    tool_call_id: ToolCallId,
    args: BashArgs,
    cwd: fs_cap::PreparedExisting,
    executable: fs_cap::PreparedExisting,
}

pub const OUTPUT_CHUNK_FLUSH_BYTES: usize = 4 * 1024;
pub const OUTPUT_CHUNK_FLUSH_INTERVAL: Duration = Duration::from_millis(50);
const OUTPUT_READ_BYTES: usize = 64 * 1024;
/// How long a killed command's output pipes may take to drain. A process
/// that left the command's process group can hold them open long after the
/// group is gone; the call ends without the rest of its output then.
const KILLED_OUTPUT_DRAIN: Duration = Duration::from_millis(250);

/// The call's display: its output as terminal segments in the order it was
/// read, SGR colour kept and every other control sequence removed, up to
/// the display budget.
#[derive(Default)]
struct MergedOutput {
    segments: Vec<TerminalSegment>,
    bytes: usize,
    truncated: bool,
    /// Lines of output past the budget, a last unfinished one included.
    dropped_lines: u64,
    dropped_open: bool,
}

impl MergedOutput {
    /// Appends `text` of `stream`, already sanitized for a terminal block.
    fn append(&mut self, stream: TerminalStream, text: &str) {
        let room = cookie_agent_protocol::MAX_TOOL_DISPLAY_BYTES.saturating_sub(self.bytes);
        let end = if self.truncated {
            0
        } else if text.len() <= room {
            text.len()
        } else {
            terminal_cut(text, room)
        };
        let (kept, rest) = text.split_at(end);
        if !kept.is_empty() {
            self.bytes += kept.len();
            match self.segments.last_mut() {
                Some(last) if last.stream == stream => last.text.push_str(kept),
                _ => self.segments.push(TerminalSegment {
                    stream,
                    text: kept.to_owned(),
                }),
            }
        }
        if !rest.is_empty() {
            self.truncated = true;
            self.dropped_lines += memchr::memchr_iter(b'\n', rest.as_bytes()).count() as u64;
            self.dropped_open = !rest.ends_with('\n');
        }
    }

    /// Erases the open line, the output after the last newline of any
    /// stream, as a carriage return followed by more of the line does.
    /// Output past the budget is gone already, so a truncated display
    /// keeps what it has.
    fn erase_open_line(&mut self) {
        if self.truncated {
            return;
        }
        for segment in self.segments.iter_mut().rev() {
            let closed = segment.text.contains('\n');
            let before = segment.text.len();
            cookie_agent_protocol::erase_open_line(&mut segment.text);
            self.bytes -= before - segment.text.len();
            if closed {
                break;
            }
        }
        self.segments.retain(|segment| !segment.text.is_empty());
    }

    /// The terminal block of the output, ending with `exit_code`.
    fn into_block(self, exit_code: Option<i32>) -> DisplayBlock {
        let omitted = self.dropped_lines + u64::from(self.truncated && self.dropped_open);
        DisplayBlock::Terminal {
            segments: self.segments,
            exit_code,
            omitted_lines: (omitted > 0).then_some(omitted),
            full: None,
        }
    }
}

/// The largest cut of `text`, sanitized for a terminal block, at most
/// `limit` bytes long that splits neither a character nor an SGR sequence.
fn terminal_cut(text: &str, limit: usize) -> usize {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    // Every escape left in sanitized text starts an SGR sequence ending in `m`.
    match text[..end].rfind('\u{1b}') {
        Some(start) if !text[start..end].contains('m') => start,
        _ => end,
    }
}

/// `text` for a terminal block, split into appends of at most
/// [`DisplayDelta::MAX_APPEND_BYTES`] that keep each SGR sequence whole.
fn terminal_chunks(text: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let mut end = terminal_cut(rest, DisplayDelta::MAX_APPEND_BYTES);
        if end == 0 {
            // A sequence longer than an append: let the sink drop it.
            end = rest.len().min(DisplayDelta::MAX_APPEND_BYTES);
            while !rest.is_char_boundary(end) {
                end += 1;
            }
        }
        chunks.push(rest[..end].to_owned());
        rest = &rest[end..];
    }
    chunks
}

/// The length of the start of `text` that holds no unfinished escape
/// sequence at its end, so that one split across two reads reaches the
/// display whole. A sequence longer than [`MAX_HELD_ESCAPE_BYTES`] is let
/// through, and the display drops it.
fn complete_escapes(text: &str) -> usize {
    let Some(start) = text.rfind('\u{1b}') else {
        return text.len();
    };
    let tail = &text.as_bytes()[start..];
    let finished = match tail.get(1) {
        None => false,
        Some(b'[') => tail[2..].iter().any(|byte| !(0x20..=0x3f).contains(byte)),
        Some(b']' | b'P' | b'X' | b'^' | b'_') => {
            tail[2..]
                .windows(2)
                .any(|pair| pair[0] == 0x07 || pair == b"\x1b\\")
                || tail.last() == Some(&0x07)
        }
        Some(_) => true,
    };
    if finished || tail.len() > MAX_HELD_ESCAPE_BYTES {
        text.len()
    } else {
        start
    }
}

/// The longest unfinished escape sequence a reader holds back.
const MAX_HELD_ESCAPE_BYTES: usize = 256;

/// The terminal stream of bash's `stream`.
const fn terminal_stream(stream: &OutputStream) -> TerminalStream {
    match stream {
        OutputStream::Stderr => TerminalStream::Stderr,
        _ => TerminalStream::Stdout,
    }
}

/// How often the live display shows a line that carriage returns keep
/// redrawing, such as a progress bar.
const PREVIEW_REDRAW_INTERVAL: Duration = Duration::from_secs(1);

/// One pipe's output as the live display shows it. A carriage return
/// redraws a line in the call's final display, but an append cannot take
/// back what the live display shows, so there a redrawn line starts a new
/// row, at most once per [`PREVIEW_REDRAW_INTERVAL`]; the redraws in
/// between are skipped. This keeps a progress bar from using up the live
/// display's budget.
#[derive(Default)]
struct Preview {
    sanitizer: TerminalSanitizer,
    /// Whether the live display's open line shows something.
    open: bool,
    /// The latest redraw of the open line, not shown yet.
    held: Option<String>,
    last_redraw: Option<tokio::time::Instant>,
}

impl Preview {
    /// What the live display appends for `piece` of raw output read at
    /// `now`, sanitized; `None` while a redraw waits.
    fn text(&mut self, piece: &str, now: tokio::time::Instant) -> Option<String> {
        let (erases, text) = self.sanitizer.sanitize(piece);
        let (erases, text) = match self.held.take() {
            Some(mut held) if !erases => {
                held.push_str(&text);
                (true, held)
            }
            Some(_) => (true, text.into_owned()),
            None => (erases, text.into_owned()),
        };
        let redraw = erases && self.open;
        if redraw
            && !text.contains('\n')
            && self
                .last_redraw
                .is_some_and(|last| now.duration_since(last) < PREVIEW_REDRAW_INTERVAL)
        {
            self.held = Some(text);
            return None;
        }
        let text = if redraw {
            self.last_redraw = Some(now);
            format!("\n{text}")
        } else {
            text
        };
        match text.rfind('\n') {
            Some(end) => self.open = end + 1 < text.len(),
            None => self.open |= !text.is_empty(),
        }
        Some(text)
    }
}

/// Where one pipe's output goes besides the captured stream.
struct OutputSinks {
    progress: ProgressSink,
    tool_call_id: ToolCallId,
    stream: OutputStream,
    /// The call's merged display; absent for background jobs.
    merged: Option<Arc<Mutex<MergedOutput>>>,
    preview: Preview,
}

impl OutputSinks {
    /// Sends `text` as one output chunk, followed by its live display
    /// previews when a foreground call shows them.
    async fn flush(&mut self, text: String) -> Result<(), ToolError> {
        if text.is_empty() {
            return Ok(());
        }
        let previews = if self.merged.is_some() {
            self.preview
                .text(&text, tokio::time::Instant::now())
                .map(|text| terminal_chunks(&text))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let name = self.stream.name();
        // A read lands on top of what is pending, and replacement characters
        // grow invalid bytes, so one flush can exceed a delta's bound.
        let mut rest = text.as_str();
        while !rest.is_empty() {
            let mut end = rest.len().min(cookie_agent_protocol::MAX_TOOL_DELTA_BYTES);
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
            self.progress
                .send(ToolProgress {
                    tool_call_id: self.tool_call_id,
                    message: String::new(),
                    display: None,
                    output: vec![cookie_agent_protocol::ToolOutputChunk {
                        stream: Some(name.into()),
                        text: rest[..end].to_owned(),
                    }],
                })
                .await?;
            rest = &rest[end..];
        }
        for chunk in previews {
            self.progress
                .send(ToolProgress {
                    output: Vec::new(),
                    tool_call_id: self.tool_call_id,
                    message: format!("bash {name}"),
                    display: Some(DisplayDelta::Append {
                        index: 0,
                        text: chunk,
                        stream: Some(terminal_stream(&self.stream)),
                    }),
                })
                .await?;
        }
        Ok(())
    }
}

async fn read_output<R>(
    mut reader: R,
    stream: OutputStream,
    progress: ProgressSink,
    tool_call_id: ToolCallId,
    merged: Option<Arc<Mutex<MergedOutput>>>,
) -> Result<(), ToolError>
where
    R: AsyncRead + Unpin,
{
    let mut sinks = OutputSinks {
        progress,
        tool_call_id,
        stream,
        merged,
        preview: Preview::default(),
    };
    // Carriage returns across reads, for the merged display.
    let mut sanitizer = TerminalSanitizer::default();
    let mut pending = String::new();
    let mut undecoded = Vec::new();
    // An escape sequence the last read ended inside of.
    let mut held = String::new();
    let mut read_buffer = vec![0_u8; OUTPUT_READ_BYTES];
    let flush = tokio::time::sleep(OUTPUT_CHUNK_FLUSH_INTERVAL);
    tokio::pin!(flush);
    loop {
        tokio::select! {
            read = reader.read(&mut read_buffer) => {
                let count = read.map_err(|error| ToolError::execution(error.to_string()))?;
                undecoded.extend_from_slice(&read_buffer[..count]);
                held.push_str(&decode_output(&mut undecoded, count == 0));
                let complete = if count == 0 { held.len() } else { complete_escapes(&held) };
                let text = held[..complete].to_owned();
                held.drain(..complete);
                if let Some(merged) = &sinks.merged {
                    // Record read arrival, independently of the per-pipe preview batches.
                    // Separate pipes cannot reconstruct the process's exact write order.
                    let (erases, clean) = sanitizer.sanitize(&text);
                    let mut merged = merged.lock().await;
                    if erases {
                        merged.erase_open_line();
                    }
                    merged.append(terminal_stream(&sinks.stream), &clean);
                }
                if pending.is_empty() {
                    flush.as_mut().reset(tokio::time::Instant::now() + OUTPUT_CHUNK_FLUSH_INTERVAL);
                }
                pending.push_str(&text);
                if count == 0 {
                    return sinks.flush(pending).await;
                }
                if pending.len() >= OUTPUT_CHUNK_FLUSH_BYTES {
                    sinks.flush(std::mem::take(&mut pending)).await?;
                }
            }
            () = &mut flush, if !pending.is_empty() => {
                sinks.flush(std::mem::take(&mut pending)).await?;
                flush.as_mut().reset(tokio::time::Instant::now() + OUTPUT_CHUNK_FLUSH_INTERVAL);
            }
        }
    }
}

fn decode_output(pending: &mut Vec<u8>, eof: bool) -> String {
    let mut text = String::new();
    let mut consumed = 0;
    while consumed < pending.len() {
        match std::str::from_utf8(&pending[consumed..]) {
            Ok(valid) => {
                text.push_str(valid);
                consumed = pending.len();
            }
            Err(error) => {
                let end = consumed + error.valid_up_to();
                text.push_str(
                    std::str::from_utf8(&pending[consumed..end]).expect("valid UTF-8 prefix"),
                );
                consumed = end;
                if let Some(length) = error.error_len() {
                    text.push('\u{fffd}');
                    consumed += length;
                } else if eof {
                    text.push('\u{fffd}');
                    consumed = pending.len();
                } else {
                    break;
                }
            }
        }
    }
    pending.drain(..consumed);
    text
}

#[cfg(unix)]
struct ProcessGroupChild {
    child: Option<Child>,
    process_group: i32,
    complete: bool,
    /// The systemd scope the shell runs in, and its record, which goes
    /// after the group is killed.
    scope: Option<(process_scope::Scope, process_scope::ScopeRecord)>,
}

#[cfg(unix)]
impl ProcessGroupChild {
    /// Stops the call's process group: `SIGTERM` to the group, so what the
    /// command runs can clean up, and `SIGKILL` after
    /// [`process_scope::STOP_GRACE`] in the background; the shell itself is
    /// killed at once, so the call ends as soon as it did before. The scope
    /// record stays until the group is gone.
    fn kill_group(&mut self) {
        let record = self.scope.as_mut().map(|(_, record)| record.take());
        process_scope::stop_process_group(self.process_group.unsigned_abs(), record);
        if let Some(child) = &mut self.child {
            let _ = child.start_kill();
        }
    }

    async fn kill_and_reap(&mut self) {
        self.kill_group();
        if let Some(child) = &mut self.child {
            let _ = child.wait().await;
        }
        self.complete = true;
    }
}

#[cfg(unix)]
impl Drop for ProcessGroupChild {
    fn drop(&mut self) {
        if !self.complete {
            self.kill_group();
            if let Some(mut child) = self.child.take()
                && let Ok(runtime) = tokio::runtime::Handle::try_current()
            {
                runtime.spawn(async move {
                    let _ = child.wait().await;
                });
            }
        }
    }
}

#[cfg(windows)]
struct JobChild {
    child: Option<Box<dyn process_wrap::tokio::ChildWrapper>>,
    complete: bool,
}

#[cfg(windows)]
impl JobChild {
    fn kill_group(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.start_kill();
        }
    }

    async fn kill_and_reap(&mut self) {
        self.kill_group();
        if let Some(child) = &mut self.child {
            let _ = child.wait().await;
        }
        self.complete = true;
    }
}

#[cfg(windows)]
impl Drop for JobChild {
    fn drop(&mut self) {
        if !self.complete {
            self.kill_group();
            if let Some(mut child) = self.child.take()
                && let Ok(runtime) = tokio::runtime::Handle::try_current()
            {
                runtime.spawn(async move {
                    let _ = child.wait().await;
                });
            }
        }
    }
}

impl BashTool {
    /// A tool working in `workspace`, the workspace of the coding runtime
    /// that offers it.
    #[must_use]
    pub fn new(workspace: &WorkspaceContext) -> Self {
        Self {
            workspace: workspace.root().to_owned(),
        }
    }
}
#[async_trait]
impl ToolProvider for BashTool {
    fn provider_id(&self) -> &'static str {
        "builtin.bash"
    }

    fn tools_for_session(&self, _: &SessionToolContext) -> Result<Vec<ToolSpec>, ToolError> {
        Ok(vec![ToolSpec {
            collision: Default::default(),
            output: cookie_agent_protocol::ToolOutputDeclaration::Named {
                streams: vec!["stdout".into(), "stderr".into()],
            },
            concurrency: cookie_agent_runtime_api::ToolConcurrency::Parallel,
            result_truncation: Default::default(),
            name: "bash".into(),
            permission_name: Self::get_permission_name("bash")?.map(Into::into),
            description: bash_tool_description().into(),
            parameters: schema::<BashArgs>(),
            background: true,
            background_default: false,
        }])
    }

    fn get_permission_name(tool_name: &str) -> Result<Option<&'static str>, ToolError> {
        match tool_name {
            "bash" => Ok(Some("bash")),
            _ => Err(ToolError::execution("bash provider received another tool")),
        }
    }

    fn get_permission_resource(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<(Option<&'static str>, Option<String>), ToolError> {
        let permission_name = Self::get_permission_name(name)?;
        let args: BashArgs = parse_args("bash", arguments.clone())?;
        if args.command.trim().is_empty() {
            return Err(ToolError::execution("command must not be empty"));
        }
        Ok((permission_name, Some(args.command)))
    }

    fn get_display_argument(
        &self,
        name: &str,
        arguments: &serde_json::Value,
    ) -> Result<String, ToolError> {
        let (_, Some(command)) = self.get_permission_resource(name, arguments)? else {
            return Err(ToolError::execution("bash permission resource is missing"));
        };
        Ok(compact_command_line(&command))
    }

    fn presentation(&self, call: &ToolCall) -> PreparedPresentation {
        let (Ok(primary), Ok(args)) = (
            self.get_display_argument(&call.name, &call.arguments),
            parse_args::<BashArgs>("bash", call.arguments.clone()),
        ) else {
            return cookie_agent_runtime_api::tool_title_only(&call.name);
        };
        cookie_agent_runtime_api::tool_presentation(&run_title(&primary), &primary)
            .with_hint(ToolHint::SHELL)
            .with_arguments([DisplayBlock::code(args.command, Some("sh".into()))])
    }

    async fn prepare(
        &self,
        _ctx: ToolPreparationContext,
        call: ToolCall,
    ) -> Result<PreparedTool, ToolError> {
        let mut args: BashArgs = parse_args("bash", call.arguments)?;
        if args.command.trim().is_empty() {
            return Err(ToolError::execution("command must not be empty"));
        }
        // Every timeout of 0 or less is the same: none.
        args.timeout = args.timeout.max(0);
        let cwd_path = self.workspace.clone();
        let (executable, cwd) = crate::blocking(move || {
            let executable_path = resolve_executable("bash")?;
            let executable = fs_cap::prepare_existing(Path::new("/"), &executable_path)?;
            let cwd = fs_cap::prepare_existing(Path::new("/"), &cwd_path)?;
            Ok((executable, cwd))
        })
        .await?;
        if executable.directory || executable.mode & 0o111 == 0 {
            return Err(ToolError::unsupported_security(
                "prepared bash executable is not an executable regular file",
            ));
        }
        if !cwd.directory {
            return Err(ToolError::unsupported_security(
                "bash cwd is not a directory",
            ));
        }
        // The command's timeout is part of what is approved: the same command
        // with another timeout is another operation.
        let normalized_arguments = serde_json::json!({
            "command": args.command,
            "timeout": args.timeout,
        });
        PreparedTool::declared(
            normalized_arguments,
            None,
            Box::new(BashExecutor {
                tool_call_id: call.id,
                args,
                cwd,
                executable,
            }),
        )
    }
}

fn bash_tool_description() -> &'static str {
    bash_tool_description_for(cfg!(windows))
}

/// The description sent on Windows, where commands run in Git Bash, or on Unix.
pub fn bash_tool_description_for(windows: bool) -> &'static str {
    if windows {
        "Run one Git Bash command in the working directory. Single-quote native Windows paths (for example, 'C:\\Users\\name\\file') or use C:/ paths. Long output is cut, and a `read_artifact` hint names the rest. The timeout applies in the background too: pass `timeout` 0 for commands that keep running, such as dev servers. Many programs hold back output written to a pipe: run Python with `-u`, or a command under `stdbuf -oL`, to see its lines as they are printed."
    } else {
        "Run one shell command in the working directory. Long output is cut, and a `read_artifact` hint names the rest. The timeout applies in the background too: pass `timeout` 0 for commands that keep running, such as dev servers. Many programs hold back output written to a pipe: run Python with `-u`, or a command under `stdbuf -oL`, to see its lines as they are printed."
    }
}

/// `Run` and the whole one-line `command`. Clients cut the title to the
/// width they have; only the title's byte bound applies here.
fn run_title(command: &str) -> String {
    format!("Run `{command}`")
}

fn compact_command_line(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The spawned shell and everything it starts: a process group on Unix, a
/// job object on Windows. Dropping it unfinished kills the whole tree.
#[cfg(unix)]
type ProcessTree = ProcessGroupChild;
#[cfg(windows)]
type ProcessTree = JobChild;

#[cfg(unix)]
impl ProcessGroupChild {
    async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.child
            .as_mut()
            .expect("prepared child exists")
            .wait()
            .await
    }

    /// The shell exited on its own: kill what it left in its group.
    async fn settle_exited(&mut self) {
        self.complete = true;
        self.kill_group();
    }

    fn pid(&self) -> Option<u32> {
        u32::try_from(self.process_group).ok()
    }

    /// Why the system killed processes of the command for memory, if it
    /// did.
    async fn kill_reason(&self) -> Option<KillReason> {
        match &self.scope {
            Some((scope, _)) => scope.kill_reason().await,
            None => None,
        }
    }
}

#[cfg(windows)]
impl JobChild {
    async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let wrapped_child = self.child.as_mut().expect("prepared child exists");
        // SAFETY: only the raw parent's wait state is observed. The wrapper
        // remains owned by JobChild and retains all job/kill state and pipes.
        let child = unsafe { wrapped_child.try_inner_child_mut() }
            .ok_or_else(|| std::io::Error::other("the shell's wrapper holds no native child"))?;
        child.wait().await
    }

    /// The shell exited on its own: kill what it left in its job.
    async fn settle_exited(&mut self) {
        self.kill_and_reap().await;
    }

    fn pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(|child| child.id())
    }

    #[allow(clippy::unused_async)]
    async fn kill_reason(&self) -> Option<KillReason> {
        None
    }
}

struct SpawnedShell {
    tree: ProcessTree,
    stdout: tokio::process::ChildStdout,
    stderr: tokio::process::ChildStderr,
}

/// Waits for `future`, giving up after `timeout_ms`; 0 waits indefinitely.
async fn within_timeout<F: std::future::Future>(timeout_ms: u64, future: F) -> Option<F::Output> {
    if timeout_ms == 0 {
        Some(future.await)
    } else {
        tokio::time::timeout(Duration::from_millis(timeout_ms), future)
            .await
            .ok()
    }
}

/// What `bash -c` runs for `command`: the command itself, after sourcing
/// the shell environment's snapshot of the user's options, aliases, and
/// functions when there is one. The command goes on a line of its own
/// because bash expands an alias only in commands it parses after the alias
/// is defined.
fn bash_script<'a>(
    command: &'a str,
    environment: Option<&ShellEnvironment>,
) -> std::borrow::Cow<'a, str> {
    match environment.and_then(ShellEnvironment::snapshot) {
        Some(snapshot) => format!(
            "source '{}' 2>/dev/null\n{command}",
            snapshot.to_string_lossy().replace('\'', "'\\''")
        )
        .into(),
        None => command.into(),
    }
}

/// Whether this process has a terminal its children could read from.
#[cfg(unix)]
fn has_controlling_terminal() -> bool {
    use std::os::unix::fs::OpenOptionsExt as _;

    static HAS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAS.get_or_init(|| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open("/dev/tty")
            .is_ok()
    })
}

/// Gives `command` a process group of its own, to kill it by, and no
/// controlling terminal. With no terminal to leave a new group does, which
/// is what a daemon gets: a `pre_exec` makes the standard library `fork`
/// rather than `posix_spawn`, and a `fork` copies the page tables of a daemon
/// that may hold hundreds of megabytes, tens of milliseconds per call.
#[cfg(unix)]
fn detach_from_terminal(command: &mut tokio::process::Command, has_terminal: bool) {
    if !has_terminal {
        command.process_group(0);
        return;
    }
    // SAFETY: `setsid` is async-signal-safe and touches no memory.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
}

impl BashExecutor {
    fn spawn(&self, environment: Option<&ShellEnvironment>) -> Result<SpawnedShell, ToolError> {
        let script = bash_script(&self.args.command, environment);
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut launch = process_scope::launch(
            ScopeKind::Bash,
            self.executable.proc_fd_path(),
            [
                std::ffi::OsStr::new("-c"),
                std::ffi::OsStr::new(script.as_ref()),
            ],
        );
        // `systemd-run` cannot open this process's `/proc/self/fd/<n>`.
        #[cfg(target_os = "linux")]
        if launch.scope().is_some() {
            launch.set_program(self.executable.process_fd_path());
        }
        let mut command = launch.command();
        shell_environment::apply(environment, &mut command);
        command
            .current_dir(self.cwd.proc_fd_path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        launch
            .finish(&mut command)
            .map_err(|error| ToolError::execution(error.to_string()))?;
        #[cfg(unix)]
        let (tree, stdout, stderr) = {
            detach_from_terminal(&mut command, has_controlling_terminal());
            let mut child = command
                .spawn()
                .map_err(|error| ToolError::execution(error.to_string()))?;
            let process_group = child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .ok_or_else(|| ToolError::execution("prepared bash child has no process id"))?;
            let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
            let scope = launch.into_scope().map(|scope| {
                let record = scope.started(
                    process_group.unsigned_abs(),
                    format!("a bash job (`{}`)", command_words(&self.args.command)),
                );
                (scope, record)
            });
            let tree = ProcessGroupChild {
                child: Some(child),
                process_group,
                complete: false,
                scope,
            };
            (tree, stdout, stderr)
        };
        #[cfg(windows)]
        let (tree, stdout, stderr) = {
            let mut wrapped = CommandWrap::from(command);
            wrapped.wrap(ProcessJobObject).wrap(KillOnDrop);
            // ProcessJobObject adds CREATE_SUSPENDED, assigns the process to the
            // job, and only then resumes its threads, so descendants cannot escape.
            let mut child = wrapped
                .spawn()
                .map_err(|error| ToolError::execution(error.to_string()))?;
            let (stdout, stderr) = (child.stdout().take(), child.stderr().take());
            let tree = JobChild {
                child: Some(child),
                complete: false,
            };
            (tree, stdout, stderr)
        };
        Ok(SpawnedShell {
            tree,
            stdout: stdout.ok_or_else(|| ToolError::execution("bash stdout pipe missing"))?,
            stderr: stderr.ok_or_else(|| ToolError::execution("bash stderr pipe missing"))?,
        })
    }

    async fn execute_process(
        self,
        progress: ProgressSink,
        cancellation: CancellationToken,
        detach: DetachPoint,
    ) -> Result<ToolResult, ToolError> {
        if cancellation.is_cancelled() {
            return Err(ToolError::execution("prepared bash cancelled"));
        }
        // Held until the command ends: its snapshot file goes with it.
        let environment = tokio::select! {
            environment = shell_environment::environment() => environment,
            () = cancellation.cancelled() => {
                return Err(ToolError::execution("prepared bash cancelled"));
            }
        };
        let SpawnedShell {
            mut tree,
            stdout,
            stderr,
        } = self.spawn(environment.as_deref())?;
        // Once the command runs, the call may move to the background.
        detach.reached(tree.pid().map(|pid| format!("Process {pid}")));
        let merged = Arc::new(Mutex::new(MergedOutput::default()));
        let mut stdout_task = tokio::spawn(read_output(
            stdout,
            OutputStream::Stdout,
            progress.clone(),
            self.tool_call_id,
            Some(merged.clone()),
        ));
        let mut stderr_task = tokio::spawn(read_output(
            stderr,
            OutputStream::Stderr,
            progress,
            self.tool_call_id,
            Some(merged.clone()),
        ));
        enum WaitOutcome {
            Finished(std::io::Result<std::process::ExitStatus>),
            TimedOut,
            Cancelled,
        }
        let outcome = {
            let wait = within_timeout(u64::try_from(self.args.timeout).unwrap_or(0), tree.wait());
            tokio::pin!(wait);
            tokio::select! {
                result = &mut wait => match result {
                    Some(result) => WaitOutcome::Finished(result),
                    None => WaitOutcome::TimedOut,
                },
                _ = cancellation.cancelled() => WaitOutcome::Cancelled,
            }
        };
        let status = match outcome {
            WaitOutcome::Finished(result) => {
                tree.settle_exited().await;
                result.map_err(|error| ToolError::execution(error.to_string()))?
            }
            WaitOutcome::TimedOut | WaitOutcome::Cancelled => {
                tree.kill_and_reap().await;
                drain_killed_output(stdout_task, stderr_task).await;
                return Err(ToolError::execution(
                    if matches!(outcome, WaitOutcome::TimedOut) {
                        "bash timed out"
                    } else {
                        "prepared bash cancelled"
                    },
                ));
            }
        };
        // A process the command left behind outside its group may keep the
        // pipes open; cancelling the call stops waiting for it.
        let readers = async {
            let stdout = (&mut stdout_task).await;
            let stderr = (&mut stderr_task).await;
            (stdout, stderr)
        };
        let outputs = tokio::select! {
            biased;
            outputs = readers => Some(outputs),
            () = cancellation.cancelled() => None,
        };
        let Some((stdout, stderr)) = outputs else {
            drain_killed_output(stdout_task, stderr_task).await;
            return Err(ToolError::execution("prepared bash cancelled"));
        };
        stdout.map_err(|error| ToolError::execution(error.to_string()))??;
        stderr.map_err(|error| ToolError::execution(error.to_string()))??;
        let kill_reason = if killed_by_sigkill(&status) {
            tree.kill_reason().await
        } else {
            None
        };
        if status.code().is_none() {
            let mut message = format!("bash {}", signal_termination(&status));
            if let Some(reason) = kill_reason {
                message.push_str(": ");
                message.push_str(reason.explanation());
            }
            return Err(ToolError::execution(message));
        }
        if let Some(reason) = kill_reason {
            // The shell lived on and reported its child's `SIGKILL`.
            merged.lock().await.append(
                TerminalStream::Stderr,
                &format!("\ncookie: {}\n", capitalized(reason.explanation())),
            );
        }
        let terminal = std::mem::take(&mut *merged.lock().await).into_block(status.code());
        Ok(ToolResult {
            display: vec![Open::Known(crate::display::fit_block(terminal, None)?)],
            background: None,
            retained_output: None,
            title: crate::safe_title("Bash"),
            output: String::new(),
            metadata: serde_json::json!({"status":status.code(),"success":status.success()}),
            attachments: Vec::new(),
            additional_messages: Vec::new(),
            loaded_tools: Vec::new(),
        })
    }
}

/// Waits up to [`KILLED_OUTPUT_DRAIN`] for the output readers of a killed
/// command, then stops them.
async fn drain_killed_output(
    mut stdout: tokio::task::JoinHandle<Result<(), ToolError>>,
    mut stderr: tokio::task::JoinHandle<Result<(), ToolError>>,
) {
    let drained = tokio::time::timeout(KILLED_OUTPUT_DRAIN, async {
        let _ = (&mut stdout).await;
        let _ = (&mut stderr).await;
    })
    .await;
    if drained.is_err() {
        stdout.abort();
        stderr.abort();
    }
}

#[async_trait]
impl PreparedExecutor for BashExecutor {
    async fn execute(
        self: Box<Self>,
        context: ToolExecutionContext,
    ) -> Result<cookie_agent_runtime_api::ToolCompletion, ToolError> {
        let result: Result<ToolResult, ToolError> = async move {
            self.execute_process(context.progress, context.cancellation, context.detach)
                .await
        }
        .await;
        result.map(cookie_agent_runtime_api::ToolCompletion::streamed)
    }
}

/// Whether the shell, or the last command it ran, ended by `SIGKILL`: a
/// signal status, or the shell's `128 + 9`.
fn killed_by_sigkill(status: &std::process::ExitStatus) -> bool {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(status);
    #[cfg(not(unix))]
    let signal: Option<i32> = None;
    signal == Some(9) || status.code() == Some(128 + 9)
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// Describes an exit status that carries no exit code.
fn signal_termination(status: &std::process::ExitStatus) -> String {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(status);
    #[cfg(not(unix))]
    let signal: Option<i32> = {
        let _ = status;
        None
    };
    signal.map_or_else(
        || "terminated by a signal".to_owned(),
        |signal| format!("terminated by signal {signal}"),
    )
}

#[cfg(unix)]
fn resolve_executable(name: &str) -> Result<PathBuf, ToolError> {
    let path =
        env::var_os("PATH").unwrap_or_else(|| OsString::from("/usr/local/bin:/usr/bin:/bin"));
    resolve_executable_in_path(name, &path)
}

#[cfg(unix)]
fn resolve_executable_in_path(name: &str, path: &std::ffi::OsStr) -> Result<PathBuf, ToolError> {
    for directory in env::split_paths(path) {
        let candidate = directory.join(name);
        let Ok(metadata) = std::fs::symlink_metadata(&candidate) else {
            continue;
        };
        if executable_metadata_is_supported(&metadata) {
            return candidate
                .canonicalize()
                .map_err(|error| ToolError::execution(error.to_string()));
        }
    }
    Err(ToolError::execution(format!(
        "unable to resolve executable `{name}` from PATH during preparation"
    )))
}

#[cfg(unix)]
fn executable_metadata_is_supported(metadata: &std::fs::Metadata) -> bool {
    !metadata.file_type().is_symlink() && metadata.is_file() && metadata.mode() & 0o111 != 0
}

#[cfg(windows)]
fn resolve_executable(name: &str) -> Result<PathBuf, ToolError> {
    static GIT_BASH: OnceLock<Result<PathBuf, String>> = OnceLock::new();

    if name != "bash" {
        return Err(ToolError::execution(format!(
            "Windows executable discovery does not support `{name}`"
        )));
    }
    GIT_BASH
        .get_or_init(discover_git_bash)
        .clone()
        .map_err(ToolError::execution)
}

#[cfg(windows)]
fn discover_git_bash() -> Result<PathBuf, String> {
    for candidate in where_executable("bash") {
        if let Some(shell) = validate_git_bash(&candidate) {
            return Ok(shell);
        }
    }

    for variable in ["EXEPATH", "MSYSTEM"] {
        let Some(value) = env::var_os(variable) else {
            continue;
        };
        for hint in env::split_paths(&value) {
            for candidate in git_bash_candidates_from_hint(&hint) {
                if let Some(shell) = validate_git_bash(&candidate) {
                    return Ok(shell);
                }
            }
        }
    }

    for candidate in [
        PathBuf::from(r"C:\Program Files\Git\bin\bash.exe"),
        PathBuf::from(r"C:\Program Files (x86)\Git\bin\bash.exe"),
    ] {
        if let Some(shell) = validate_git_bash(&candidate) {
            return Ok(shell);
        }
    }

    for git in where_executable("git") {
        for candidate in git_bash_candidates_from_git(&git) {
            if let Some(shell) = validate_git_bash(&candidate) {
                return Ok(shell);
            }
        }
    }

    Err("git-bash not found; install Git for Windows and ensure its bin directory or git.exe is on PATH"
        .to_owned())
}

/// Searches `PATH` in-process for `name`, like `where.exe name` does.
///
/// A cold `where.exe` launch can take tens of seconds on Windows, and it is
/// only a PATH walk. `where.exe` also searches the current directory first;
/// that is deliberately not reproduced. The current directory is the
/// workspace, so it would let a repository plant a `bash.exe` that gets
/// executed, and every candidate must still pass `validate_git_bash`, which
/// requires a Git for Windows layout, so a real install is never found there.
#[cfg(windows)]
fn where_executable(name: &str) -> Vec<PathBuf> {
    let path = env::var_os("PATH").unwrap_or_default();
    let pathext = env::var_os("PATHEXT");
    cookie_agent_protocol::paths::search_path_candidates(
        name,
        &path.to_string_lossy(),
        pathext
            .as_deref()
            .map(|value| value.to_string_lossy())
            .as_deref(),
        |candidate| candidate.is_file(),
    )
}

#[cfg(windows)]
fn git_bash_candidates_from_hint(hint: &Path) -> Vec<PathBuf> {
    let mut roots = vec![hint.to_owned()];
    if hint
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("bin") || name.eq_ignore_ascii_case("cmd"))
        && let Some(parent) = hint.parent()
    {
        roots.push(parent.to_owned());
    }
    roots
        .into_iter()
        .flat_map(|root| {
            [
                root.join("bash.exe"),
                root.join("bin").join("bash.exe"),
                root.join("usr").join("bin").join("bash.exe"),
            ]
        })
        .collect()
}

#[cfg(windows)]
fn git_bash_candidates_from_git(git: &Path) -> Vec<PathBuf> {
    let Some(directory) = git.parent() else {
        return Vec::new();
    };
    let mut roots = vec![directory.to_owned()];
    if directory
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("shims"))
        && let Some(scoop) = directory.parent()
    {
        roots.push(scoop.join("apps").join("git").join("current"));
    }
    if let Some(parent) = directory.parent() {
        roots.push(parent.to_owned());
        if directory
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
            && let Some(grandparent) = parent.parent()
        {
            roots.push(grandparent.to_owned());
        }
    }
    roots
        .into_iter()
        .flat_map(|root| {
            [
                root.join("bin").join("bash.exe"),
                root.join("usr").join("bin").join("bash.exe"),
            ]
        })
        .collect()
}

#[cfg(windows)]
fn validate_git_bash(candidate: &Path) -> Option<PathBuf> {
    let canonical = candidate.canonicalize().ok()?;
    if canonical
        .file_name()
        .is_none_or(|name| !name.eq_ignore_ascii_case("bash.exe"))
        || is_system32_bash(&canonical)
        || !canonical.metadata().ok()?.is_file()
    {
        return None;
    }

    let bin = canonical.parent()?;
    let root = if bin
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name.eq_ignore_ascii_case("usr"))
    {
        bin.parent()?.parent()?
    } else {
        bin.parent()?
    };
    [
        root.join("cmd").join("git.exe"),
        root.join("bin").join("git.exe"),
        root.join("mingw64").join("bin").join("git.exe"),
        root.join("mingw32").join("bin").join("git.exe"),
    ]
    .iter()
    .any(|git| git.is_file())
    .then_some(canonical)
}

#[cfg(windows)]
fn is_system32_bash(path: &Path) -> bool {
    is_system32_bash_with_identity(path, canonical_system32_bash())
}

#[cfg(windows)]
fn canonical_system32_bash() -> Option<&'static Path> {
    static SYSTEM32_BASH: OnceLock<Option<PathBuf>> = OnceLock::new();

    SYSTEM32_BASH
        .get_or_init(|| canonical_system32_bash_from_windows_directory(&windows_directory()?))
        .as_deref()
}

#[cfg(windows)]
fn windows_directory() -> Option<PathBuf> {
    use windows_sys::Win32::System::SystemInformation::GetWindowsDirectoryW;

    let mut buffer = vec![0_u16; 260];
    loop {
        let length =
            unsafe { GetWindowsDirectoryW(buffer.as_mut_ptr(), u32::try_from(buffer.len()).ok()?) };
        if length == 0 {
            break;
        }
        let length = usize::try_from(length).ok()?;
        if length < buffer.len() {
            return Some(PathBuf::from(OsString::from_wide(&buffer[..length])));
        }
        if length > 32_767 {
            break;
        }
        buffer.resize(length + 1, 0);
    }

    select_windows_directory(
        None,
        env::var_os("SYSTEMROOT").map(PathBuf::from),
        env::var_os("WINDIR").map(PathBuf::from),
    )
}

#[cfg(windows)]
fn select_windows_directory(
    api: Option<PathBuf>,
    system_root: Option<PathBuf>,
    windir: Option<PathBuf>,
) -> Option<PathBuf> {
    api.or(system_root).or(windir)
}

#[cfg(windows)]
fn canonical_system32_bash_from_windows_directory(windows: &Path) -> Option<PathBuf> {
    windows
        .join("System32")
        .canonicalize()
        .ok()
        .map(|system32| system32.join("bash.exe"))
}

#[cfg(windows)]
fn is_system32_bash_with_identity(path: &Path, system32_bash: Option<&Path>) -> bool {
    is_system32_shaped_bash(path)
        || system32_bash.is_some_and(|system32| windows_paths_eq(path, system32))
}

#[cfg(windows)]
fn is_system32_shaped_bash(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("bash.exe"))
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name.eq_ignore_ascii_case("System32"))
}

#[cfg(windows)]
fn windows_paths_eq(left: &Path, right: &Path) -> bool {
    use std::path::{Component, Prefix};

    fn drive_letter(prefix: Prefix<'_>) -> Option<u8> {
        match prefix {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter),
            _ => None,
        }
    }

    fn components_eq(left: Component<'_>, right: Component<'_>) -> bool {
        match (left, right) {
            (Component::Prefix(left), Component::Prefix(right)) => {
                match (drive_letter(left.kind()), drive_letter(right.kind())) {
                    (Some(left), Some(right)) => left.eq_ignore_ascii_case(&right),
                    _ => left.as_os_str().eq_ignore_ascii_case(right.as_os_str()),
                }
            }
            (left, right) => left.as_os_str().eq_ignore_ascii_case(right.as_os_str()),
        }
    }

    let mut left = left.components();
    let mut right = right.components();
    loop {
        match (left.next(), right.next()) {
            (Some(left), Some(right)) if components_eq(left, right) => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

#[cfg(all(test, unix))]
mod tests;

#[cfg(all(test, windows))]
mod windows_tests {
    use std::{
        ffi::OsString,
        os::windows::ffi::{OsStrExt, OsStringExt},
        path::{Path, PathBuf},
        process::Command,
        time::Duration,
    };

    use windows_sys::Win32::{
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        Storage::FileSystem::GetShortPathNameW,
        System::Threading::{OpenProcess, WaitForSingleObject},
    };

    use super::{
        CommandWrap, KillOnDrop, ProcessJobObject, canonical_system32_bash,
        canonical_system32_bash_from_windows_directory, git_bash_candidates_from_git,
        is_system32_bash, is_system32_bash_with_identity, resolve_executable,
        select_windows_directory, windows_paths_eq,
    };

    const TEST_NAME: &str = "bash::windows_tests::job_object_kills_spawned_process_tree";

    fn single_quote_for_bash(value: &str) -> String {
        format!("'{}'", value.replace('\'', "'\\''"))
    }

    fn short_path(path: &Path) -> Option<PathBuf> {
        let wide = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<_>>();
        let required = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
        if required == 0 {
            return None;
        }
        let mut output = vec![0_u16; required as usize];
        let written = unsafe { GetShortPathNameW(wide.as_ptr(), output.as_mut_ptr(), required) };
        (written != 0 && written < required)
            .then(|| PathBuf::from(OsString::from_wide(&output[..written as usize])))
    }

    #[test]
    fn discovery_rejects_wsl_and_covers_scoop_git_shims() {
        let system32 = Path::new(r"C:\Windows\System32\bash.exe");
        assert!(windows_paths_eq(
            Path::new(r"\\?\C:\Windows\System32\bash.exe"),
            system32,
        ));
        assert!(windows_paths_eq(
            Path::new(r"c:\WINDOWS\system32\BASH.EXE"),
            system32,
        ));
        assert!(!windows_paths_eq(
            Path::new(r"C:\Windows\System32-evil\bash.exe"),
            system32,
        ));

        let candidates =
            git_bash_candidates_from_git(Path::new(r"C:\Users\name\scoop\shims\git.exe"));
        assert!(candidates.iter().any(|candidate| {
            candidate
                .to_string_lossy()
                .eq_ignore_ascii_case(r"C:\Users\name\scoop\apps\git\current\bin\bash.exe")
        }));
    }

    #[test]
    fn system32_guard_fails_closed_without_trusted_identity() {
        for candidate in [
            r"C:\Windows\System32\bash.exe",
            r"\\?\C:\Windows\System32\bash.exe",
            r"c:\WINDOWS\system32\BASH.EXE",
        ] {
            assert!(is_system32_bash_with_identity(Path::new(candidate), None));
        }
        assert!(!is_system32_bash_with_identity(
            Path::new(r"C:\Windows\System32-evil\bash.exe"),
            None,
        ));
    }

    #[test]
    fn system32_guard_rejects_shape_with_mismatched_identity() {
        let fake_identity = Path::new(r"\\?\D:\FakeWindows\System32\bash.exe");
        assert!(is_system32_bash_with_identity(
            Path::new(r"C:\Windows\System32\bash.exe"),
            Some(fake_identity),
        ));
        assert!(!is_system32_bash_with_identity(
            Path::new(r"C:\Windows\System32-evil\bash.exe"),
            Some(fake_identity),
        ));
    }

    #[test]
    fn windows_directory_resolution_handles_missing_and_unusable_windir() {
        let api = PathBuf::from(r"C:\Windows");
        assert_eq!(
            select_windows_directory(Some(api.clone()), None, None),
            Some(api.clone())
        );
        assert_eq!(
            select_windows_directory(None, Some(api.clone()), None),
            Some(api)
        );
        assert_eq!(select_windows_directory(None, None, None), None);

        let directory = tempfile::tempdir().expect("temporary root");
        let unusable_windir = directory.path().join("missing-windows");
        let selected = select_windows_directory(None, None, Some(unusable_windir))
            .expect("WINDIR fallback selected");
        let identity = canonical_system32_bash_from_windows_directory(&selected);
        assert_eq!(identity, None);
        assert!(is_system32_bash_with_identity(
            Path::new(r"C:\Windows\System32\bash.exe"),
            identity.as_deref(),
        ));
    }

    #[test]
    fn system32_short_name_is_rejected_when_available() {
        let Some(system32) = canonical_system32_bash() else {
            return;
        };
        let Some(short) = short_path(system32) else {
            return;
        };
        if !windows_paths_eq(&short, system32) {
            let canonical_short = short.canonicalize().expect("canonicalize 8.3 alias");
            assert!(is_system32_bash(&canonical_short));
        }
    }

    #[test]
    fn discovered_git_bash_reads_native_windows_paths() {
        let shell = resolve_executable("bash").expect("Git Bash on windows-latest");
        let directory = tempfile::tempdir().expect("temporary root");
        let file = directory.path().join("native path.txt");
        std::fs::write(&file, b"native-path-round-trip").expect("write fixture");

        let native = file.to_string_lossy();
        let slash_form = native.replace('\\', "/");
        for path in [native.as_ref(), slash_form.as_str()] {
            let output = Command::new(&shell)
                .args(["-c", &format!("cat -- {}", single_quote_for_bash(path))])
                .output()
                .expect("invoke discovered Git Bash");
            assert!(
                output.status.success(),
                "Git Bash could not read {path:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(output.stdout, b"native-path-round-trip");
        }
    }

    #[tokio::test]
    async fn job_object_kills_spawned_process_tree() {
        if std::env::var_os("COOKIE_JOB_LEAF").is_some() {
            tokio::time::sleep(Duration::from_secs(30)).await;
            return;
        }
        if let Some(pid_file) = std::env::var_os("COOKIE_JOB_PARENT") {
            let mut leaves = Vec::new();
            for _ in 0..8 {
                leaves.push(
                    tokio::process::Command::new(std::env::current_exe().unwrap())
                        .args(["--exact", TEST_NAME, "--nocapture"])
                        .env("COOKIE_JOB_LEAF", "1")
                        .spawn()
                        .expect("spawn leaf"),
                );
            }
            std::fs::write(
                pid_file,
                leaves
                    .iter()
                    .map(|leaf| leaf.id().expect("leaf pid").to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            )
            .expect("pid file");
            drop(leaves);
            return;
        }

        let directory = tempfile::tempdir().expect("temporary root");
        let pid_file = directory.path().join("leaf.pid");
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", TEST_NAME, "--nocapture"])
            .env("COOKIE_JOB_PARENT", &pid_file);
        let mut wrapped = CommandWrap::from(command);
        wrapped.wrap(ProcessJobObject).wrap(KillOnDrop);
        let mut parent = wrapped.spawn().expect("spawn suspended job parent");
        let leaf_pids = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                // The writer's `File::create` is observable before its
                // `write_all`; retry until the pid list is fully present.
                let ready = std::fs::read_to_string(&pid_file).ok().and_then(|pids| {
                    pids.split(',')
                        .map(|pid| pid.parse::<u32>().ok())
                        .collect::<Option<Vec<_>>>()
                });
                if let Some(pids) = ready {
                    break pids;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("leaves started");
        let parent_status = tokio::time::timeout(Duration::from_secs(2), async {
            // SAFETY: the wrapper remains alive and only parent wait state changes.
            unsafe { parent.try_inner_child_mut() }
                .expect("a native child")
                .wait()
                .await
        })
        .await
        .expect("parent prompt return was delayed by descendants")
        .expect("parent wait");
        assert!(parent_status.success());
        parent.start_kill().expect("terminate job");
        tokio::time::timeout(Duration::from_secs(5), parent.wait())
            .await
            .expect("parent terminated")
            .expect("parent wait");

        const SYNCHRONIZE: u32 = 0x0010_0000;
        for leaf_pid in leaf_pids {
            let leaf = unsafe { OpenProcess(SYNCHRONIZE, 0, leaf_pid) };
            if !leaf.is_null() {
                let waited = unsafe { WaitForSingleObject(leaf, 5_000) };
                unsafe {
                    CloseHandle(leaf);
                }
                assert_eq!(waited, WAIT_OBJECT_0, "leaf survived job termination");
            }
        }
    }
}

/// The first words of a command, for naming its job: its first line, up to
/// 40 characters.
fn command_words(command: &str) -> String {
    let line = command.trim().lines().next().unwrap_or_default().trim();
    let mut words = line.chars().take(40).collect::<String>();
    if words.len() < line.len() {
        words.push('…');
    }
    words
}
