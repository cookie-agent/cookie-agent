//! Background calls: tool calls the host detached, as
//! `docs/site/specs/background-tools.md` specifies.
//!
//! A call of a background-capable tool is detached when the model starts it
//! with `background` or the user moves it there, once it reaches its detach
//! point. The engine commits an immediate result for the call and keeps its
//! execution running here: the same future, output capture, and
//! cancellation, no longer the run's. When the execution ends, the engine
//! renders the result the foreground call would have returned, wraps it in
//! `<background_result>`, and sends it as a `Tool`-owned producer message. It
//! reports only once the immediate result is durably committed; a call that
//! never commits, a revert past it, or deleting its session kills the
//! execution without a report, and so does engine shutdown.

use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    future::Future,
    pin::Pin,
    sync::Mutex,
    time::Duration,
};

use cookie_agent_protocol::{
    PersistedToolResult, ProducerDeliveryMode, ProducerId, ProducerIdempotencyKey, ProducerOwner,
    ProducerSendParams, RetainedToolOutput, RunId, SessionId, ToolBackground, ToolBackgroundState,
    ToolCallId, ToolCallTermination, ToolTerminationOutcome,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{
    Engine, EngineError, messaging::producers::ProducerAuthority, output_capture::OutputCapture,
};

use crate::{ToolCompletion, ToolError, ToolProgress, ToolResultTruncationPolicy};

/// Idempotency key of the one completion message a background call sends.
const COMPLETION_KEY: &str = "background-completion";

/// How long a stopped call gets to end before its execution is dropped.
const STOP_CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);

/// How many ended background calls stay readable by job ID, newest kept.
const FINISHED_JOBS_KEPT: usize = 64;

/// Live background calls, keyed by the tool call they came from.
pub(crate) struct BackgroundTaskState {
    jobs: Mutex<HashMap<ToolCallId, Job>>,
    /// Background calls that ended with their output stored, newest last,
    /// so their job IDs still read.
    finished: Mutex<VecDeque<FinishedJob>>,
    /// The sessions whose background calls changed.
    changes: tokio::sync::broadcast::Sender<SessionId>,
}

impl Default for BackgroundTaskState {
    fn default() -> Self {
        Self {
            jobs: Mutex::default(),
            finished: Mutex::default(),
            changes: tokio::sync::broadcast::channel(64).0,
        }
    }
}

impl BackgroundTaskState {
    /// Installs the cache's bounded artifact owner before releasing the
    /// capture's broader publication guard. The caller still holds its
    /// operation handoff (the tree's publication read guard).
    fn remember_finished(&self, job: FinishedJob) {
        let mut finished = self.finished.lock().unwrap_or_else(|p| p.into_inner());
        if finished.len() == FINISHED_JOBS_KEPT {
            finished.pop_front();
        }
        finished.push_back(job);
        finished
            .back()
            .expect("just queued the finished job")
            .capture
            .release_publication();
    }

    pub(super) fn finished_artifacts(&self, tree: SessionId) -> BTreeSet<String> {
        self.finished
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|job| job.tree == tree)
            .filter_map(|job| job.capture.finished()?.artifact_digest().map(str::to_owned))
            .collect()
    }

    pub(super) fn forget_finished_sessions(&self, deleted: &HashSet<SessionId>) {
        self.finished
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|job| !deleted.contains(&job.session));
    }

    /// The background calls of `session` still running whose tool is one of
    /// `tools`, as `job (tool)`.
    pub(crate) fn running_calls_of(
        &self,
        session: SessionId,
        tools: &std::collections::BTreeSet<String>,
    ) -> Vec<String> {
        let mut calls = self
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .filter(|job| job.session == session && tools.contains(&job.tool))
            .map(|job| format!("{} ({})", job.job, job.tool))
            .collect::<Vec<_>>();
        calls.sort();
        calls
    }

    /// The background calls not yet done: running, or ended with their
    /// result still to commit.
    pub(crate) fn pending_count(&self) -> usize {
        self.jobs.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    /// The runtime of each background call not yet done that executes on
    /// one.
    pub(crate) fn pending_runtimes(&self) -> Vec<String> {
        self.jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .filter_map(|job| job.runtime.clone())
            .collect()
    }

    /// The session and runtime of each pending call that executes on a
    /// runtime.
    pub(crate) fn pending_calls(&self) -> Vec<(SessionId, String)> {
        self.jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .filter_map(|job| Some((job.session, job.runtime.clone()?)))
            .collect()
    }
}

pub(crate) use cookie_agent_protocol::BackgroundActor;

struct Job {
    session: SessionId,
    /// The runtime the call executes on; `None` for a base-layer tool.
    runtime: Option<String>,
    job: String,
    tool: String,
    display: Option<String>,
    started_at: jiff::Timestamp,
    detached_at: jiff::Timestamp,
    by: BackgroundActor,
    /// Drops the execution without a report.
    kill: CancellationToken,
    /// Asks the execution to stop; it still reports.
    stop: CancellationToken,
    stopped_by: Option<BackgroundActor>,
    /// Cancelled once the execution has ended.
    ended: CancellationToken,
    /// Released once the immediate result commits as completed.
    arm: Option<oneshot::Sender<()>>,
    /// The call's output, readable by job ID while it runs.
    capture: Option<OutputCapture>,
}

/// A background call that ended, kept so its job ID still reads.
struct FinishedJob {
    session: SessionId,
    tree: SessionId,
    job: String,
    tool: String,
    display: Option<String>,
    started_at: jiff::Timestamp,
    ended_at: jiff::Timestamp,
    status: &'static str,
    capture: OutputCapture,
}

/// What `read_artifact` returns for a background call's job ID.
pub(crate) struct JobRead {
    pub(crate) output: String,
    /// Whether the call is still running.
    pub(crate) running: bool,
    /// The page read, when the read named a stream or a window rather
    /// than asking for the snapshot.
    pub(crate) page: Option<cookie_agent_runtime_api::text_tools::NumberedPage>,
    pub(crate) streams: Option<Vec<super::stream_pages::StreamWindow>>,
}

/// Whether `name` has the shape of a job ID, `job_<8 hex>`.
pub(crate) fn is_job_id(name: &str) -> bool {
    name.strip_prefix("job_").is_some_and(|hex| {
        hex.len() == 8
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

/// `seconds` as a short duration: `45s`, `12m 04s`, `3h 02m`.
fn duration_text(seconds: i64) -> String {
    let seconds = seconds.max(0);
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3_600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3_600, seconds % 3_600 / 60),
    }
}

/// A background call's argument as a compact single-line label.
fn short_background_display(display: &str) -> String {
    display
        .chars()
        .take(120)
        .map(|ch| match ch {
            '\n' | '\r' => ' ',
            ch => ch,
        })
        .collect()
}

#[cfg(test)]
#[test]
fn background_display_arguments_are_single_line_and_keep_at_most_120_characters() {
    let input = format!("line one\n{}", "é".repeat(200));
    let label = short_background_display(&input);
    assert_eq!(label.chars().count(), 120);
    assert!(label.starts_with("line one é"));
    assert!(!label.contains('\n'));
}

/// The job ID of the background call that came from `tool_call_id`.
pub(crate) fn job_id(tool_call_id: ToolCallId) -> String {
    let hex = tool_call_id.to_string().replace('-', "");
    format!("job_{}", &hex[hex.len() - 8..])
}

/// A running call the engine is detaching.
pub(super) struct DetachedCall {
    pub(super) session: SessionId,
    pub(super) tool_call_id: ToolCallId,
    /// The tool's published name.
    pub(super) tool: String,
    /// The runtime the tool executes on; `None` for a base-layer tool.
    pub(super) runtime: Option<String>,
    /// The call's display argument, for the notification row.
    pub(super) display: Option<String>,
    pub(super) by: BackgroundActor,
    pub(super) started_at: jiff::Timestamp,
    /// The tool's line for the immediate result.
    pub(super) note: Option<String>,
    pub(super) artifact_handoff: tokio::sync::OwnedRwLockReadGuard<()>,
    pub(super) execution: Pin<Box<dyn Future<Output = Result<ToolCompletion, ToolError>> + Send>>,
    pub(super) progress: mpsc::Receiver<ToolProgress>,
    pub(super) capture: Option<OutputCapture>,
    pub(super) truncation: ToolResultTruncationPolicy,
    pub(super) cancellation: CancellationToken,
}

impl Engine {
    /// Detaches `call`: registers its background job, keeps its execution
    /// running, and returns the immediate result to commit for the call.
    pub(super) async fn detach_call(
        &self,
        call: DetachedCall,
    ) -> Result<PersistedToolResult, ToolError> {
        let job = job_id(call.tool_call_id);
        let producer_id = self
            .register_producer(call.session, tool_authority(call.tool_call_id))
            .await
            .map_err(|error| ToolError::execution(error.to_string()))?;
        let (arm_sender, arm) = oneshot::channel();
        let kill = CancellationToken::new();
        let stop = CancellationToken::new();
        let ended = CancellationToken::new();
        self.inner
            .background
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                call.tool_call_id,
                Job {
                    session: call.session,
                    runtime: call.runtime.clone(),
                    job: job.clone(),
                    tool: call.tool.clone(),
                    display: call.display.clone(),
                    started_at: call.started_at,
                    detached_at: jiff::Timestamp::now(),
                    by: call.by,
                    kill: kill.clone(),
                    stop: stop.clone(),
                    stopped_by: None,
                    ended: ended.clone(),
                    arm: Some(arm_sender),
                    capture: call.capture.clone(),
                },
            );
        self.notify_background_changed(call.session);
        let immediate =
            immediate_result(&job, call.by, call.note.as_deref(), call.capture.is_some());
        let runtime = self
            .inner
            .runtime
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok());
        let (session, tool_call_id) = (call.session, call.tool_call_id);
        let started = runtime.is_some_and(|runtime| {
            self.spawn_admission_task(
                &runtime,
                self.clone().run_detached(
                    call,
                    job,
                    producer_id,
                    Signals {
                        kill,
                        stop,
                        ended,
                        arm,
                    },
                ),
            )
        });
        if !started {
            self.release_background_job(session, tool_call_id, producer_id);
            return Err(ToolError::execution("engine is shutting down"));
        }
        Ok(immediate)
    }

    async fn run_detached(
        self,
        call: DetachedCall,
        job: String,
        producer_id: ProducerId,
        mut signals: Signals,
    ) {
        let DetachedCall {
            session,
            tool_call_id,
            tool,
            display,
            started_at,
            artifact_handoff: _artifact_handoff,
            mut execution,
            mut progress,
            capture,
            truncation,
            cancellation,
            ..
        } = call;
        let cleanup = tokio::time::sleep(Duration::MAX);
        tokio::pin!(cleanup);
        let mut stopping = false;
        let outcome = loop {
            tokio::select! {
                outcome = &mut execution => break Some(outcome),
                // Display previews need a reader; the capture already has the bytes.
                Some(_) = progress.recv() => {}
                () = signals.stop.cancelled(), if !stopping => {
                    stopping = true;
                    cancellation.cancel();
                    cleanup.as_mut().reset(tokio::time::Instant::now() + STOP_CLEANUP_TIMEOUT);
                }
                () = &mut cleanup, if stopping => break Some(Err(ToolError::execution(
                    "stopped; the call did not end within its cleanup deadline",
                ))),
                () = signals.kill.cancelled() => break None,
            }
        };
        drop(execution);
        signals.ended.cancel();
        self.notify_background_changed(session);
        let Some(outcome) = outcome else {
            self.release_background_job(session, tool_call_id, producer_id);
            return;
        };
        let stopped_by = self
            .inner
            .background
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&tool_call_id)
            .and_then(|job| job.stopped_by);
        let (status, result, error) = match outcome {
            Ok(completion) => {
                let failed = completion.failed;
                match super::tool_execution::finalize_output(
                    capture.as_ref(),
                    completion,
                    failed,
                    truncation,
                )
                .await
                {
                    Ok(result) => (
                        if failed { "failed" } else { "completed" },
                        Some(result),
                        None,
                    ),
                    Err(error) => ("failed", None, Some(error.to_string())),
                }
            }
            Err(error) => {
                let message = error.to_string();
                let partial = super::tool_execution::finalize_output(
                    capture.as_ref(),
                    super::tool_execution::incomplete_completion(&message),
                    true,
                    truncation,
                )
                .await
                .ok();
                ("failed", partial, Some(message))
            }
        };
        let status = if stopped_by.is_some() {
            "stopped"
        } else {
            status
        };
        if let Some(capture) = capture
            .as_ref()
            .filter(|capture| capture.finished().is_some())
        {
            self.inner.background.remember_finished(FinishedJob {
                session,
                tree: self.inner.artifacts.tree_for(session),
                job: job.clone(),
                tool: tool.clone(),
                display: display.clone(),
                started_at,
                ended_at: jiff::Timestamp::now(),
                status,
                capture: capture.clone(),
            });
        }
        let body = render_background_result(
            &job,
            &tool,
            status,
            stopped_by,
            result.as_ref(),
            error.as_deref(),
        );
        let retained = result.and_then(|result| result.retained_output);
        let summary = match display.as_deref().filter(|display| !display.is_empty()) {
            Some(display) => format!("{tool} {status}: {display}"),
            None => format!("{tool} {status}"),
        };
        tokio::select! {
            armed = &mut signals.arm => if armed.is_err() {
                self.release_background_job(session, tool_call_id, producer_id);
                return;
            },
            () = signals.kill.cancelled() => {
                self.release_background_job(session, tool_call_id, producer_id);
                return;
            }
        }
        let mut backoff = super::helpers::RETRY_BACKOFF.delays();
        loop {
            let (summary, body, retained) = (summary.clone(), body.clone(), retained.clone());
            let handoff = self.inner.artifacts.hold(session).await;
            let committed = self
                .on_actor(session, move |engine| {
                    let _artifact_handoff = handoff;
                    engine.commit_background_completion_direct(
                        session,
                        tool_call_id,
                        producer_id,
                        &summary,
                        body,
                        retained,
                    )
                })
                .await;
            let futile = committed
                .as_ref()
                .is_err_and(super::helpers::retry_is_futile);
            if committed.is_ok()
                || futile
                || self.admission_tasks_closing()
                || signals.kill.is_cancelled()
            {
                break;
            }
            tokio::select! {
                () = tokio::time::sleep(backoff.next_delay()) => {}
                () = signals.kill.cancelled() => break,
            }
        }
        self.release_background_job(session, tool_call_id, producer_id);
    }

    /// The background calls of `session`, oldest first.
    pub fn background_calls(
        &self,
        session: SessionId,
    ) -> Vec<cookie_agent_protocol::BackgroundCall> {
        let mut calls = self
            .inner
            .background
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|(_, job)| job.session == session && !job.ended.is_cancelled())
            .map(
                |(tool_call_id, job)| cookie_agent_protocol::BackgroundCall {
                    job: job.job.clone(),
                    tool: job.tool.clone(),
                    tool_call_id: *tool_call_id,
                    display: job.display.clone(),
                    started_at: job.started_at,
                    detached_at: job.detached_at,
                    by: job.by,
                    agent_task: false,
                },
            )
            .collect::<Vec<_>>();
        calls.extend(self.running_subagent_turns(session));
        calls.extend(self.acp_background_calls(session));
        calls.sort_by_key(|call| call.detached_at);
        calls
    }

    /// The client panel's running-call list, with capture counts for the
    /// model. Only look up captures for calls owned by this session.
    pub(crate) fn list_background_text(&self, session: SessionId) -> String {
        use std::fmt::Write as _;

        let calls = self.background_calls(session);
        if calls.is_empty() {
            let mut output = "Nothing is running in the background.".to_owned();
            self.push_list_subagents_hint(session, &mut output);
            return output;
        }
        let captures = self
            .inner
            .background
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter_map(|(id, job)| {
                if job.session != session || job.ended.is_cancelled() {
                    return None;
                }
                Some((*id, job.capture.clone()?))
            })
            .collect::<std::collections::HashMap<_, _>>();
        let now = jiff::Timestamp::now();
        let mut output = format!("{} running in the background:\n", calls.len());
        let mut has_agent_task = false;
        for call in calls {
            let is_turn = !call.agent_task && call.job != job_id(call.tool_call_id);
            let elapsed = duration_text(now.as_second() - call.started_at.as_second());
            let state = if is_turn { "turn running" } else { "running" };
            let _ = write!(output, "- {} · {}", call.job, call.tool);
            if let Some(display) = call
                .display
                .as_deref()
                .filter(|display| !display.is_empty())
            {
                let display = short_background_display(display);
                let _ = write!(output, " · `{display}`");
            }
            let _ = write!(output, " · {state} {elapsed}");
            if call.agent_task || (is_turn && call.tool == "subagent") {
                output.push_str(" · managed by the ACP harness");
                has_agent_task |= call.agent_task;
            } else if !is_turn {
                output.push_str(match call.by {
                    BackgroundActor::Model => " · backgrounded by you",
                    BackgroundActor::User => " · moved to the background by the user",
                });
            }
            if !is_turn
                && !call.agent_task
                && let Some(counts) = captures
                    .get(&call.tool_call_id)
                    .and_then(OutputCapture::live_line_counts)
            {
                let _ = write!(output, " · output so far: {counts}");
            }
            output.push('\n');
        }
        output.push_str("Read a call's output with `read_artifact(artifact=\"<job>\")` and stop it with `stop_background(job=\"<job>\")`; stop a subagent's turn with `stop_background(subagent=\"<session ID>\")`.");
        if has_agent_task {
            output.push_str(" Use the ACP harness's own tools to read or stop its commands.");
        }
        self.push_list_subagents_hint(session, &mut output);
        output
    }

    /// Ends a `list_background` result with where the subagents it leaves
    /// out are listed, when `list_subagents` is offered to `session`
    /// (`docs/site/specs/large-sessions.md` section 3.5).
    fn push_list_subagents_hint(&self, session: SessionId, output: &mut String) {
        if self
            .inner
            .store
            .get(session)
            .is_ok_and(|session| session.log.last_model_offers_tool("list_subagents"))
        {
            output.push_str(
                "\nIdle and archived subagents are not listed here; list_subagents lists them.",
            );
        }
    }

    /// The turns `session`'s direct children are running on their own: every
    /// running turn but the first turn of a foreground delegation, which its
    /// call still waits for. Each lists under the child's handle, which
    /// `stop_background` accepts.
    fn running_subagent_turns(
        &self,
        session: SessionId,
    ) -> Vec<cookie_agent_protocol::BackgroundCall> {
        self.child_runs_of(session)
            .into_iter()
            .filter_map(|(run, child, started_at)| {
                let projection = self.subagent_turn_running(child, run)?;
                let cookie_agent_protocol::SessionOrigin::Delegated {
                    parent_tool_call_id,
                    ..
                } = projection.meta.origin
                else {
                    return None;
                };
                // An ACP agent's own subagent came from no call of
                // `delegate_subagent`.
                let tool = if projection.log.is_acp_subagent() {
                    "subagent"
                } else {
                    "delegate_subagent"
                };
                Some(cookie_agent_protocol::BackgroundCall {
                    job: projection
                        .meta
                        .short_id
                        .clone()
                        .unwrap_or_else(|| child.to_string()),
                    tool: tool.into(),
                    tool_call_id: parent_tool_call_id,
                    display: projection
                        .meta
                        .title
                        .as_ref()
                        .map(|title| title.as_str().to_owned())
                        .or_else(|| Some(projection.creation_agent.agent.to_string())),
                    started_at,
                    detached_at: started_at,
                    by: BackgroundActor::Model,
                    agent_task: false,
                })
            })
            .collect()
    }

    /// The active runs of `session`'s direct children, with when each
    /// started.
    fn child_runs_of(&self, session: SessionId) -> Vec<(RunId, SessionId, jiff::Timestamp)> {
        self.inner
            .sessions
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|(_, active)| active.parent == Some(session))
            .map(|(run, active)| (*run, active.session, active.started_at))
            .collect()
    }

    /// The projection of `child`, when its active `run` is a turn it runs
    /// on its own.
    fn subagent_turn_running(
        &self,
        child: SessionId,
        run: RunId,
    ) -> Option<std::sync::Arc<crate::session::SessionProjection>> {
        let projection = self.inner.store.get(child).ok()?;
        // A run whose end is appended no longer counts, though its task has
        // yet to drop it from the active runs: the parent refreshes on that
        // append, not on the drop.
        let ended = projection
            .run_outcome(run)
            .ok()
            .flatten()
            .is_some_and(|run| {
                !matches!(
                    run.status,
                    cookie_agent_protocol::SessionStatus::Running
                        | cookie_agent_protocol::SessionStatus::Idle
                )
            });
        (!ended && !self.foreground_waits_for(child, run)).then_some(projection)
    }

    /// Tells subscribers `session`'s background calls changed, and the
    /// store what the session now waits on.
    pub(super) fn notify_background_changed(&self, session: SessionId) {
        let _ = self.inner.background.changes.send(session);
        self.refresh_live_waiting(session);
    }

    /// Whether a direct child of `session` is running a turn on its own,
    /// one [`Self::background_calls`] lists.
    pub(super) fn has_running_subagent_turn(&self, session: SessionId) -> bool {
        self.child_runs_of(session)
            .into_iter()
            .any(|(run, child, _)| self.subagent_turn_running(child, run).is_some())
    }

    /// The sessions whose background calls change, as they change.
    pub fn subscribe_background_changes(&self) -> tokio::sync::broadcast::Receiver<SessionId> {
        self.inner.background.changes.subscribe()
    }

    /// Reads the output of background call `job` of `session`'s tree, as
    /// `read_artifact` does given a job ID: with neither `stream` nor
    /// `request`, a snapshot rendered as the call's result would be if it
    /// ended now; otherwise a page of one stream. A call stays readable
    /// while it runs and, once it ends with its output stored, among the
    /// last [`FINISHED_JOBS_KEPT`] that ended, until the daemon restarts.
    pub(crate) async fn read_job(
        &self,
        session: SessionId,
        job: &str,
        stream: Option<String>,
        request: Option<cookie_agent_runtime_api::text_tools::LineRequest>,
    ) -> Result<JobRead, ToolError> {
        let root = self
            .session_root(session)
            .map_err(|error| ToolError::execution(error.to_string()))?;
        let _hold = self.inner.artifacts.publication(root).read_owned().await;
        let same_tree = |owner: SessionId| {
            self.session_root(owner)
                .is_ok_and(|owner_root| owner_root == root)
        };
        let running = self
            .inner
            .background
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .filter(|candidate| candidate.job == job)
            .filter_map(|candidate| {
                Some((
                    candidate.session,
                    candidate.capture.clone()?,
                    candidate.tool.clone(),
                    candidate.display.clone(),
                    candidate.started_at,
                ))
            })
            .collect::<Vec<_>>();
        let found = running
            .into_iter()
            .find(|(owner, ..)| same_tree(*owner))
            .map(|(_, capture, tool, display, started_at)| {
                (capture, tool, display, started_at, None)
            });
        let found = match found {
            Some(found) => Some(found),
            None => {
                let finished = self
                    .inner
                    .background
                    .finished
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .iter()
                    .rev()
                    .filter(|candidate| candidate.job == job)
                    .map(|candidate| {
                        (
                            candidate.session,
                            candidate.capture.clone(),
                            candidate.tool.clone(),
                            candidate.display.clone(),
                            candidate.started_at,
                            Some((candidate.ended_at, candidate.status)),
                        )
                    })
                    .collect::<Vec<_>>();
                finished
                    .into_iter()
                    .find(|(owner, ..)| same_tree(*owner))
                    .map(|(_, capture, tool, display, started_at, ended)| {
                        (capture, tool, display, started_at, ended)
                    })
            }
        };
        let Some((capture, tool, display, started_at, ended)) = found else {
            return Err(ToolError::execution(format!(
                "no background call `{job}` in this session tree to read: a call reads by its \
                 job ID while it runs and for a while after it ends, until the daemon \
                 restarts; after that, read the artifact its <background_result> names"
            )));
        };
        let what = match display.as_deref().filter(|display| !display.is_empty()) {
            Some(display) => format!("{tool} `{}`", display.replace('\n', " ")),
            None => tool,
        };
        if stream.is_none() && request.is_none() {
            let now = jiff::Timestamp::now();
            let state = match ended {
                Some((ended_at, status)) => format!(
                    "{status} after {}",
                    duration_text(ended_at.as_second() - started_at.as_second())
                ),
                // A call can end between the lookup and the snapshot.
                None if capture.finished().is_some() => "ended".to_owned(),
                None => format!(
                    "running for {}",
                    duration_text(now.as_second() - started_at.as_second())
                ),
            };
            let running = state.starts_with("running");
            let body = capture.snapshot(job);
            let body = if body.trim().is_empty() {
                if running {
                    "(no output yet)"
                } else {
                    "(no output)"
                }
                .to_owned()
            } else {
                body
            };
            return Ok(JobRead {
                output: format!("[job {job}: {what}; {state}]\n\n{body}"),
                running,
                page: None,
                streams: None,
            });
        }
        let request = match request {
            Some(request) => request,
            None => cookie_agent_runtime_api::text_tools::LineRequest::new(None, None)?,
        };
        let label = match &stream {
            Some(stream) => format!("job {job}/{stream}"),
            None => format!("job {job}"),
        };
        if stream.is_none() && capture.stream_names().iter().any(Option::is_some) {
            let (mut pages, finished) =
                super::blocking_io::run(move || capture.read_streams_blocking(request, &label))
                    .await??;
            if !finished {
                if !pages.text.ends_with('\n') {
                    pages.text.push('\n');
                }
                let counts = pages.line_counts();
                pages
                    .text
                    .push_str(&format!("[job {job} is still running: {counts} so far]"));
            }
            return Ok(JobRead {
                output: pages.text,
                running: !finished,
                page: None,
                streams: Some(pages.streams),
            });
        }
        let read = super::blocking_io::run(move || {
            capture.read_page_blocking(stream.as_deref(), request, &label)
        })
        .await??;
        let mut output = read.page.text_with_continuation();
        if !read.finished {
            if !output.is_empty() && !output.ends_with('\n') {
                output.push('\n');
            }
            output.push_str(&format!(
                "[job {job} is still running: {} so far]",
                cookie_agent_runtime_api::text_tools::counted(read.page.total_lines, "line")
            ));
        }
        Ok(JobRead {
            output,
            running: !read.finished,
            page: Some(read.page),
            streams: None,
        })
    }

    /// Stops the background call `job` of `session` as the user; see
    /// `stop_background`.
    pub async fn stop_background_as_user(
        &self,
        session: SessionId,
        job: &str,
    ) -> Result<(), EngineError> {
        self.stop_background(session, job, BackgroundActor::User)
            .await
    }

    /// Stops the background call `job` of `session`'s tree on behalf of
    /// `by`, and returns once its execution has ended. It still reports,
    /// with `status="stopped"`. `job` may also be the handle of a direct
    /// child, whose running turn is stopped and reports as a subagent.
    pub(crate) async fn stop_background(
        &self,
        session: SessionId,
        job: &str,
        by: BackgroundActor,
    ) -> Result<(), EngineError> {
        match self.stop_background_call(session, job, by).await {
            Err(_) if self.is_direct_subagent(session, job) => {
                self.stop_subagent_turn(session, job, by).await
            }
            stopped => stopped,
        }
    }

    /// Stops the turn the direct child `subagent` of `session` is running,
    /// on behalf of `by`; its `<subagent_report>` follows with status
    /// `stopped`. A job ID is refused with the call that stops it.
    pub(crate) async fn stop_subagent_turn(
        &self,
        session: SessionId,
        subagent: &str,
        by: BackgroundActor,
    ) -> Result<(), EngineError> {
        if !self.is_direct_subagent(session, subagent) && self.running_call(session, subagent) {
            return Err(EngineError::Runtime(format!(
                "`{subagent}` is a background call, not a subagent: stop it with `stop_background(job=\"{subagent}\")`"
            )));
        }
        self.stop_subagent(session, subagent, stop_reason(by)).await
    }

    /// Whether `reference` names a direct child of `session`.
    fn is_direct_subagent(&self, session: SessionId, reference: &str) -> bool {
        self.resolve_subagent_target(
            session,
            reference,
            super::delegation::handles::SubagentScope::DirectChildren,
        )
        .is_ok()
    }

    /// Whether `job` is a background call of `session`'s tree that has not
    /// ended.
    fn running_call(&self, session: SessionId, job: &str) -> bool {
        let Ok(root) = self.session_root(session) else {
            return false;
        };
        self.inner
            .background
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .filter(|candidate| candidate.job == job && !candidate.ended.is_cancelled())
            .map(|candidate| candidate.session)
            .collect::<Vec<_>>()
            .into_iter()
            .any(|owner| self.session_root(owner).is_ok_and(|owner| owner == root))
    }

    /// Stops the background call `job` of `session`'s tree on behalf of
    /// `by`, and returns once its execution has ended. A subagent's session
    /// ID is refused with the call that stops its turn.
    pub(crate) async fn stop_background_call(
        &self,
        session: SessionId,
        job: &str,
        by: BackgroundActor,
    ) -> Result<(), EngineError> {
        let root = self.session_root(session)?;
        let candidates = self
            .inner
            .background
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|(_, candidate)| candidate.job == job)
            .map(|(tool_call_id, candidate)| (*tool_call_id, candidate.session))
            .collect::<Vec<_>>();
        let mut found = None;
        for (tool_call_id, owner) in candidates {
            if self
                .session_root(owner)
                .is_ok_and(|owner_root| owner_root == root)
            {
                found = Some(tool_call_id);
                break;
            }
        }
        let ended = found.and_then(|tool_call_id| {
            let mut jobs = self
                .inner
                .background
                .jobs
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let entry = jobs.get_mut(&tool_call_id)?;
            if entry.ended.is_cancelled() {
                return None;
            }
            entry.stopped_by.get_or_insert(by);
            entry.stop.cancel();
            Some(entry.ended.clone())
        });
        let Some(ended) = ended else {
            if self.is_direct_subagent(session, job) {
                return Err(EngineError::Runtime(format!(
                    "`{job}` is a subagent's session ID, not a job: stop its turn with `stop_background(subagent=\"{job}\")`"
                )));
            }
            if self.acp_terminal_running(session, job) {
                return Err(EngineError::Runtime(format!(
                    "`{job}` is the ACP agent's own command: the agent runs it, so ask the agent to stop it"
                )));
            }
            return Err(EngineError::Runtime(format!(
                "no running background call `{job}` in this session tree"
            )));
        };
        ended.cancelled().await;
        Ok(())
    }
}

/// The reason a stopped subagent turn records.
fn stop_reason(by: BackgroundActor) -> Option<String> {
    Some(
        match by {
            BackgroundActor::Model => "stopped by its parent with `stop_background`",
            BackgroundActor::User => "stopped by the user",
        }
        .into(),
    )
}

struct Signals {
    kill: CancellationToken,
    stop: CancellationToken,
    ended: CancellationToken,
    arm: oneshot::Receiver<()>,
}

fn tool_authority(tool_call_id: ToolCallId) -> ProducerAuthority {
    ProducerAuthority {
        owner: ProducerOwner::Tool { tool_call_id },
        connection_epoch: None,
    }
}

/// The result committed for a call when it is detached.
fn immediate_result(
    job: &str,
    by: BackgroundActor,
    note: Option<&str>,
    readable: bool,
) -> PersistedToolResult {
    let lead = match by {
        BackgroundActor::Model => format!("Started in the background as job {job}."),
        BackgroundActor::User => format!(
            "User manually moved this call to the background; it is still running as job {job}."
        ),
    };
    let read = if readable {
        format!(" Read its output so far with `read_artifact(artifact=\"{job}\")`.")
    } else {
        String::new()
    };
    let mut output = format!(
        "{lead} You will get a <background_result job=\"{job}\"> with its result when it \
         finishes; do not wait for it or run it again.{read} Stop it with \
         `stop_background(job=\"{job}\")`."
    );
    if let Some(note) = note.filter(|note| !note.trim().is_empty()) {
        output.push('\n');
        output.push_str(note.trim());
    }
    PersistedToolResult {
        title: cookie_agent_protocol::SafeDisplayText::new("Moved to the background")
            .expect("static title is valid"),
        display: cookie_agent_runtime_api::bounded_tool_display(&output),
        output,
        background: Some(ToolBackground {
            state: ToolBackgroundState::Job,
            by,
            job: Some(job.to_owned()),
        }),
        retained_output: None,
        metadata: serde_json::Value::Null,
        attachments: Vec::new(),
        additional_messages: Vec::new(),
        loaded_tools: Vec::new(),
    }
}

/// The result committed for a call whose work reports itself (a subagent)
/// when it moves to the background: nothing keeps running under a job, so
/// the result points at the work's own reports instead.
pub(super) fn self_reporting_result(
    by: BackgroundActor,
    note: Option<&str>,
) -> PersistedToolResult {
    let mut output = match by {
        BackgroundActor::Model => "Started in the background.".to_owned(),
        BackgroundActor::User => {
            "User manually moved this call to the background; the work is still running.".to_owned()
        }
    };
    if let Some(note) = note.filter(|note| !note.trim().is_empty()) {
        output.push('\n');
        output.push_str(note.trim());
    }
    output.push_str("\nIts results arrive as reports when they are ready; do not wait for them.");
    PersistedToolResult {
        title: cookie_agent_protocol::SafeDisplayText::new("Moved to the background")
            .expect("static title is valid"),
        display: cookie_agent_runtime_api::bounded_tool_display(&output),
        output,
        background: Some(ToolBackground {
            state: ToolBackgroundState::SelfReporting,
            by,
            job: None,
        }),
        retained_output: None,
        metadata: serde_json::Value::Null,
        attachments: Vec::new(),
        additional_messages: Vec::new(),
        loaded_tools: Vec::new(),
    }
}

/// The `<background_result>` element a background call reports.
fn render_background_result(
    job: &str,
    tool: &str,
    status: &str,
    stopped_by: Option<BackgroundActor>,
    result: Option<&PersistedToolResult>,
    error: Option<&str>,
) -> String {
    let escape = cookie_agent_protocol::model_text::escape_xml_attribute;
    let mut body = format!(
        "<background_result job=\"{}\" tool=\"{}\" status=\"{status}\">\n",
        escape(job),
        escape(tool)
    );
    match stopped_by {
        Some(BackgroundActor::Model) => body.push_str("Stopped with `stop_background`.\n"),
        Some(BackgroundActor::User) => body.push_str("User stopped this background call.\n"),
        None => {}
    }
    if let Some(result) = result {
        body.push_str(&crate::model_history::tool_result_text(result));
        body.push('\n');
    }
    if let Some(error) = error {
        body.push_str(error);
        body.push('\n');
    }
    body.push_str("</background_result>");
    body
}

/// Whether a termination is the starting call's own committed completion,
/// the only state in which its job may report back.
pub(super) fn completed_start(termination: &ToolCallTermination) -> bool {
    termination.result.is_some()
        && match termination.outcome {
            ToolTerminationOutcome::Completed => true,
            ToolTerminationOutcome::Cancelled => termination
                .error
                .as_ref()
                .is_some_and(|error| error.code.as_str() == super::CANCELLED_AFTER_COMPLETION),
            _ => false,
        }
}

impl Engine {
    pub(super) fn admission_tasks_closing(&self) -> bool {
        self.inner
            .delegation
            .admission_tasks_closing
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Settles the job of a just-appended termination: its committed
    /// completion arms it, anything else (including a failed append) kills it.
    pub(super) fn settle_background_job(&self, tool_call_id: ToolCallId, committed: bool) {
        let mut jobs = self
            .inner
            .background
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let Some(job) = jobs.get_mut(&tool_call_id) else {
            return;
        };
        if committed {
            if let Some(arm) = job.arm.take() {
                let _ = arm.send(());
            }
        } else {
            job.kill.cancel();
        }
    }

    /// Kills the jobs whose starting call no longer survives in `session`'s log.
    pub(super) fn kill_reverted_background_jobs(
        &self,
        session: SessionId,
    ) -> Result<(), EngineError> {
        // The session's jobs: no pass over a log that has none.
        let mut gone = self
            .inner
            .background
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|(_, job)| job.session == session)
            .map(|(tool_call_id, _)| *tool_call_id)
            .collect::<HashSet<_>>();
        if gone.is_empty() {
            return Ok(());
        }
        for event in self.inner.store.log(session)?.history()? {
            if let super::Event::ToolCallTerminated { termination } = &event?.payload
                && completed_start(termination)
            {
                gone.remove(&termination.tool_call_id);
            }
        }
        let jobs = self
            .inner
            .background
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        for tool_call_id in gone {
            if let Some(job) = jobs.get(&tool_call_id) {
                job.kill.cancel();
            }
        }
        Ok(())
    }

    /// Kills every job started in a deleted session.
    pub(super) fn kill_deleted_background_jobs(&self, deleted: &HashSet<SessionId>) {
        for job in self
            .inner
            .background
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
        {
            if deleted.contains(&job.session) {
                job.kill.cancel();
            }
        }
    }

    fn release_background_job(
        &self,
        session: SessionId,
        tool_call_id: ToolCallId,
        producer_id: ProducerId,
    ) {
        if let Some(job) = self
            .inner
            .background
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&tool_call_id)
        {
            job.kill.cancel();
        }
        self.drop_producer_registration(session, producer_id);
    }

    /// Accepts a finished job's report once, if its starting call still
    /// stands in the session's log.
    pub(super) fn commit_background_completion_direct(
        &self,
        session: SessionId,
        tool_call_id: ToolCallId,
        producer_id: ProducerId,
        summary: &str,
        body: String,
        retained_output: Option<RetainedToolOutput>,
    ) -> Result<(), EngineError> {
        let authority = tool_authority(tool_call_id);
        let mut started = false;
        for event in self.inner.store.log(session)?.history()? {
            match &event?.payload {
                super::Event::ToolCallTerminated { termination }
                    if termination.tool_call_id == tool_call_id && completed_start(termination) =>
                {
                    started = true;
                }
                super::Event::ProducerMessageAccepted { producer_owner, .. }
                    if *producer_owner == authority.owner =>
                {
                    return Ok(());
                }
                _ => {}
            }
        }
        if !started {
            return Ok(());
        }
        self.accept_producer_with_output_direct(
            &authority,
            ProducerSendParams {
                session_id: session,
                producer_id,
                mode: ProducerDeliveryMode::Steer,
                idempotency_key: ProducerIdempotencyKey::new(COMPLETION_KEY)
                    .expect("static background idempotency key is valid"),
                description: super::messaging::producers::producer_description(
                    "Background: ",
                    summary,
                ),
                body,
            },
            None,
            retained_output,
        )
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_ids_take_the_random_end_of_the_call_id() {
        let call = ToolCallId::new_v7();
        let job = job_id(call);
        assert!(job.starts_with("job_") && job.len() == 12, "{job}");
        assert!(call.to_string().replace('-', "").ends_with(&job[4..]));
    }

    #[test]
    fn immediate_results_say_who_moved_the_call_and_keep_the_note() {
        let model = immediate_result(
            "job_1a2b3c4d",
            BackgroundActor::Model,
            Some("Process 42"),
            true,
        );
        assert!(
            model
                .output
                .starts_with("Started in the background as job job_1a2b3c4d.")
        );
        assert!(
            model
                .output
                .contains("Stop it with `stop_background(job=\"job_1a2b3c4d\")`.\nProcess 42")
        );
        assert_eq!(
            model.background,
            Some(ToolBackground {
                state: ToolBackgroundState::Job,
                by: BackgroundActor::Model,
                job: Some("job_1a2b3c4d".into()),
            })
        );
        let user = immediate_result("job_1a2b3c4d", BackgroundActor::User, None, true);
        assert!(
            user.output
                .starts_with("User manually moved this call to the background")
        );
        assert_eq!(
            user.background
                .as_ref()
                .and_then(|background| background.job.as_deref()),
            Some("job_1a2b3c4d")
        );
        assert_eq!(user.metadata, serde_json::Value::Null);
    }

    #[test]
    fn background_results_wrap_the_foreground_text_and_say_who_stopped_them() {
        let result = PersistedToolResult {
            title: cookie_agent_protocol::SafeDisplayText::new("Bash").unwrap(),
            output: "[stdout]\nok\n".into(),
            display: Vec::new(),
            background: None,
            retained_output: None,
            metadata: serde_json::json!({"status": 0}),
            attachments: Vec::new(),
            additional_messages: Vec::new(),
            loaded_tools: Vec::new(),
        };
        let completed =
            render_background_result("job_1", "bash", "completed", None, Some(&result), None);
        assert_eq!(
            completed,
            format!(
                "<background_result job=\"job_1\" tool=\"bash\" status=\"completed\">\n{}\n</background_result>",
                crate::model_history::tool_result_text(&result)
            )
        );
        let stopped = render_background_result(
            "job_1",
            "a\"<b",
            "stopped",
            Some(BackgroundActor::User),
            None,
            Some("cancelled"),
        );
        assert_eq!(
            stopped,
            "<background_result job=\"job_1\" tool=\"a&quot;&lt;b\" status=\"stopped\">\nUser stopped \
             this background call.\ncancelled\n</background_result>"
        );
    }
}

#[cfg(test)]
mod artifact_handoff_tests {
    use super::*;
    use crate::runtime::tests::support::custom_fixture;
    use cookie_agent_protocol::{ToolCompletionOutput, ToolOutputDeclaration};
    use cookie_agent_runtime_api::text_tools::LineRequest;

    #[tokio::test]
    async fn a_finished_job_keeps_only_its_output_until_cache_eviction() {
        let (fixture, selection) = custom_fixture();
        let engine = &fixture.engine;
        let root = engine.create_session(selection.clone()).unwrap().session_id;
        let other = engine.create_session(selection).unwrap().session_id;
        let router = &engine.inner.artifacts;
        let capture =
            OutputCapture::new(router.clone(), root, ToolOutputDeclaration::Single, 1, 30)
                .await
                .unwrap();
        let mut completion = super::super::tool_execution::incomplete_completion("capture");
        completion.output = ToolCompletionOutput::Single {
            text: "first line\na middle line that must be read from the blob\nlast line\n".into(),
        };
        let result = capture.finish(completion, false).await.unwrap();
        let retained = result.retained_output.unwrap();
        let stream = &retained.streams[0];
        assert!(stream.truncated);
        let digest = stream.sha256.as_ref().unwrap().as_str();
        let (_, orphan) = router.retain(root, b"unrelated orphan").unwrap();
        let cache = &engine.inner.background;
        let now = jiff::Timestamp::now();
        let job = "job_00000000";
        let snapshot = |tree, job: String, capture| FinishedJob {
            session: tree,
            tree,
            job,
            tool: "test".into(),
            display: None,
            started_at: now,
            ended_at: now,
            status: "completed",
            capture,
        };
        cache.remember_finished(snapshot(root, job.into(), capture));
        engine.reap_tree_artifacts(root, std::time::Instant::now());
        assert!(router.blob_path(root, digest).is_file());
        assert!(
            !router.blob_path(root, &orphan).exists(),
            "the cache does not pin its whole tree"
        );
        let read = engine
            .read_job(
                root,
                job,
                None,
                Some(LineRequest::new(Some(2), Some(1)).unwrap()),
            )
            .await
            .unwrap();
        assert!(
            read.output
                .contains("a middle line that must be read from the blob")
        );

        let other_capture =
            OutputCapture::new(router.clone(), other, ToolOutputDeclaration::Single, 2, 100)
                .await
                .unwrap();
        let mut completion = super::super::tool_execution::incomplete_completion("other");
        completion.output = ToolCompletionOutput::Single {
            text: "other job\n".into(),
        };
        other_capture.finish(completion, false).await.unwrap();
        for index in 1..=FINISHED_JOBS_KEPT {
            cache.remember_finished(snapshot(
                other,
                format!("job_{index:08x}"),
                other_capture.clone(),
            ));
        }
        engine.reap_tree_artifacts(root, std::time::Instant::now());
        assert!(
            !router.blob_path(root, digest).exists(),
            "eviction released the last temporary owner"
        );
        engine.shutdown().await;
    }
}
