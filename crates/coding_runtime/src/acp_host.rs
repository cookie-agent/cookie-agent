//! The runtime's end of the ACP agent relay
//! (`docs/site/specs/acp-agents.md` section 7).
//!
//! A runtime hosts the ACP agents the daemon declares in
//! `runtime/initialize` (a template's, or `[runtimes.local]` for the
//! daemon's own runtime), else its own machine's, and reports them in its
//! initialize result. `agent/start` runs an agent's command without a shell
//! in the runtime's home directory, in its own process group (a job object
//! on Windows), with the runtime's environment and the agent's `env`. Each
//! line the agent writes to its standard output goes to the daemon as
//! `agent/message`, unchanged; each `agent/message` from the daemon becomes
//! one line of its standard input. Its standard error is kept as a bounded
//! tail, which `agent/exited` carries when the process ends. `agent/stop`
//! and the end of the connection kill it.
//!
//! `agent/mcp_open` opens a bridge socket ([`crate::acp_bridge`]) for one of
//! the agent's sessions; each connection to it is numbered, and its lines
//! travel as `agent/mcp` both ways until it ends (`agent/mcp_closed`) or
//! the daemon closes the bridge (`agent/mcp_close`).

use std::{
    collections::{BTreeMap, HashMap},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use cookie_agent_protocol::errors;
use cookie_agent_runtime_api::process_scope::{self, ScopeKind};
use cookie_agent_runtime_api::shell_environment::{self, ShellEnvironment};
use cookie_agent_runtime_api::{
    DiagnosticTail,
    protocol::{
        AcpAgentReport, AcpAgentSettings, AgentExitedParams, AgentMcpBridgeRef,
        AgentMcpClosedParams, AgentMcpOpenResult, AgentMcpParams, AgentMessageParams, AgentRef,
        AgentsChangedParams, Empty, method,
    },
    rpc::{IncomingNotification, IncomingRequest, Peer, RpcError},
};
#[cfg(windows)]
use process_wrap::tokio::JobObject;
#[cfg(unix)]
use process_wrap::tokio::ProcessGroup;
use process_wrap::tokio::{ChildWrapper, CommandWrap};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

use crate::acp_bridge::{BridgeListener, BridgeStream};

/// The longest line an agent or a bridge connection may send: a runtime
/// protocol frame.
const MAX_LINE_BYTES: usize = cookie_agent_runtime_api::protocol::MAX_FRAME_BYTES;

/// How long stopping an agent waits for its process group to be gone.
const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn agent_error(agent: &str, detail: impl Into<String>) -> RpcError {
    errors::AGENT_FAILED
        .error()
        .field("agent", agent)
        .detail(detail.into())
        .into()
}

/// The ACP agents of one runtime connection and their processes.
pub(crate) struct AcpHost {
    peer: Peer,
    /// The argument vector `--socket <path>` is appended to, to make a
    /// bridge's command.
    bridge_command: Vec<String>,
    agents: Mutex<BTreeMap<String, AcpAgentSettings>>,
    processes: Mutex<HashMap<AgentRef, Arc<AgentProcess>>>,
    bridges: Mutex<HashMap<String, Arc<Bridge>>>,
    next_bridge: AtomicU64,
    /// Cancelled when the connection ends: every process and bridge stops.
    stop: CancellationToken,
}

struct AgentProcess {
    /// Lines to write to its standard input.
    input: mpsc::UnboundedSender<String>,
    /// Kills it.
    kill: CancellationToken,
    /// Cancelled once it has ended and been reaped, killed or not.
    ended: CancellationToken,
    /// Cancelled once its `agent/exited` has gone to the daemon, or will
    /// not because the connection ended.
    reported: CancellationToken,
    /// The bridges opened for it, closed with it.
    bridges: Mutex<Vec<String>>,
}

struct Bridge {
    /// Lines to each connection, by number.
    connections: Mutex<HashMap<u64, mpsc::UnboundedSender<String>>>,
    close: CancellationToken,
}

impl AcpHost {
    pub(crate) fn new(peer: Peer, bridge_command: Vec<String>, stop: CancellationToken) -> Self {
        Self {
            peer,
            bridge_command,
            agents: Mutex::default(),
            processes: Mutex::default(),
            bridges: Mutex::default(),
            next_bridge: AtomicU64::new(1),
            stop,
        }
    }

    /// Takes the declarations, once, at `runtime/initialize`.
    pub(crate) fn declare(&self, agents: Vec<AcpAgentSettings>) -> Result<(), String> {
        let agents = validated(agents)?;
        *lock(&self.agents) = agents;
        Ok(())
    }

    /// The agents as the initialize result and `runtime/agents_changed`
    /// report them, in ID order.
    pub(crate) fn reports(&self) -> Vec<AcpAgentReport> {
        lock(&self.agents)
            .values()
            .map(AcpAgentReport::from)
            .collect()
    }

    /// Replaces the declarations with `agents`, stopping the processes of
    /// agents removed or changed, and reports the change.
    pub(crate) async fn replace(&self, agents: Vec<AcpAgentSettings>) -> Result<(), String> {
        let agents = validated(agents)?;
        let stale = {
            let mut current = lock(&self.agents);
            let stale = lock(&self.processes)
                .keys()
                .filter(|key| agents.get(&key.agent) != current.get(&key.agent))
                .cloned()
                .collect::<Vec<_>>();
            *current = agents;
            stale
        };
        for agent in stale {
            self.stop_agent(&agent).await;
        }
        let _ = self
            .peer
            .notify(
                method::AGENTS_CHANGED,
                &AgentsChangedParams {
                    agents: self.reports(),
                },
            )
            .await;
        Ok(())
    }

    /// Answers the `agent/*` requests; `None` for any other method.
    pub(crate) async fn handle_request(
        self: &Arc<Self>,
        request: &IncomingRequest,
    ) -> Option<Result<serde_json::Value, RpcError>> {
        let result = match request.method.as_str() {
            method::AGENT_START => match request.params::<AgentRef>() {
                Ok(agent) => {
                    let environment = shell_environment::environment().await;
                    self.start(agent, environment.as_deref())
                        .map(|()| json_empty())
                }
                Err(error) => Err(error),
            },
            method::AGENT_STOP => match request.params::<AgentRef>() {
                Ok(agent) => {
                    self.stop_agent(&agent).await;
                    Ok(json_empty())
                }
                Err(error) => Err(error),
            },
            method::AGENT_MCP_OPEN => match request.params::<AgentRef>() {
                Ok(agent) => self.open_bridge(&agent).and_then(|result| {
                    serde_json::to_value(result).map_err(|error| {
                        RpcError::Protocol(format!("bridge result does not serialize: {error}"))
                    })
                }),
                Err(error) => Err(error),
            },
            _ => return None,
        };
        Some(result)
    }

    /// Handles the `agent/*` notifications; `false` for any other method.
    pub(crate) fn handle_notification(&self, notification: &IncomingNotification) -> bool {
        match notification.method.as_str() {
            method::AGENT_MESSAGE => {
                match notification.params::<AgentMessageParams>() {
                    Ok(params) => {
                        let key = AgentRef {
                            agent: params.agent,
                            process: params.process,
                        };
                        let process = lock(&self.processes).get(&key).cloned();
                        match process {
                            Some(process) => {
                                let _ = process.input.send(params.message.to_string());
                            }
                            None => eprintln!(
                                "cookie runtime: a message for ACP agent `{}`, which is not \
                                 running, was dropped",
                                key.agent
                            ),
                        }
                    }
                    Err(error) => eprintln!("cookie runtime: unreadable `agent/message`: {error}"),
                }
                true
            }
            method::AGENT_MCP => {
                match notification.params::<AgentMcpParams>() {
                    Ok(params) => {
                        let sender = lock(&self.bridges).get(&params.bridge).and_then(|bridge| {
                            lock(&bridge.connections).get(&params.connection).cloned()
                        });
                        if let Some(sender) = sender {
                            let _ = sender.send(params.message.to_string());
                        }
                    }
                    Err(error) => eprintln!("cookie runtime: unreadable `agent/mcp`: {error}"),
                }
                true
            }
            method::AGENT_MCP_CLOSE => {
                if let Ok(params) = notification.params::<AgentMcpBridgeRef>() {
                    self.close_bridge(&params.bridge);
                }
                true
            }
            _ => false,
        }
    }

    /// Starts `agent`'s process in `environment`, the user's shell
    /// environment when there is one, under the agent's own `env`.
    fn start(
        self: &Arc<Self>,
        key: AgentRef,
        environment: Option<&ShellEnvironment>,
    ) -> Result<(), RpcError> {
        let agent = key.agent.as_str();
        let agents = lock(&self.agents);
        let settings = agents.get(agent).cloned().ok_or_else(|| {
            agent_error(agent, format!("the runtime hosts no ACP agent `{agent}`"))
        })?;
        if !settings.enabled {
            return Err(agent_error(
                agent,
                format!("ACP agent `{agent}` is disabled"),
            ));
        }
        let mut processes = lock(&self.processes);
        drop(agents);
        if processes.contains_key(&key) {
            return Ok(());
        }
        let (program, arguments) = settings
            .command
            .split_first()
            .ok_or_else(|| agent_error(agent, "the agent's command is empty"))?;
        // In a systemd scope of its own where scopes work, so everything the
        // agent runs itself is apart from the runtime and other agents.
        let launch = process_scope::launch(
            ScopeKind::Acp,
            cookie_agent_protocol::paths::resolve_program(program, &settings.env),
            arguments,
        );
        let mut command = launch.command();
        shell_environment::apply(environment, &mut command);
        command.envs(&settings.env);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Ok(home) = cookie_agent_protocol::paths::home_dir() {
            command.current_dir(home);
        }
        let spawn_failed = |error: std::io::Error| {
            agent_error(agent, format!("failed to run `{program}`: {error}"))
        };
        launch.finish(&mut command).map_err(spawn_failed)?;
        let mut wrapped = CommandWrap::from(command);
        #[cfg(unix)]
        wrapped.wrap(ProcessGroup::leader());
        #[cfg(windows)]
        wrapped.wrap(JobObject);
        let mut child = wrapped.spawn().map_err(spawn_failed)?;
        let (Some(stdin), Some(stdout), Some(stderr)) = (
            child.stdin().take(),
            child.stdout().take(),
            child.stderr().take(),
        ) else {
            let _ = child.start_kill();
            return Err(agent_error(agent, "the process has no stdio pipes"));
        };
        let process_group = child.id();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut scope = launch.into_scope().and_then(|scope| {
            let record = scope.started(process_group?, format!("the ACP agent {agent}"));
            Some((scope, record))
        });
        let (input, input_rx) = mpsc::unbounded_channel();
        let kill = self.stop.child_token();
        let ended = CancellationToken::new();
        let reported = CancellationToken::new();
        let process = Arc::new(AgentProcess {
            input,
            kill: kill.clone(),
            ended: ended.clone(),
            reported: reported.clone(),
            bridges: Mutex::default(),
        });
        processes.insert(key.clone(), Arc::clone(&process));
        drop(processes);
        let tail = DiagnosticTail::default();
        let stderr_done = CancellationToken::new();
        tokio::spawn(capture_stderr(stderr, tail.clone(), stderr_done.clone()));
        tokio::spawn(write_lines(stdin, input_rx, kill.clone()));
        let host = Arc::clone(self);
        tokio::spawn(async move {
            // A helper may inherit stdout and keep the pipe open long after
            // the leader dies. Drain final frames, but don't wait for EOF.
            let drain = process_scope::STOP_GRACE;
            let mut relay = std::pin::pin!(host.relay_output(&key, stdout, &tail));
            let mut exit = std::pin::pin!(wait_for(child, &kill));
            let ((status, mut message), result) = tokio::select! {
                status = &mut exit => (status, tokio::time::timeout(drain, relay).await.unwrap_or(Ok(()))),
                result = &mut relay => {
                    // Stop on read or send failure, but keep a normal
                    // exit's status when EOF races it.
                    if result.is_err() {
                        kill.cancel();
                    }
                    (exit.await, result)
                }
            };
            if let Err(reason) = result {
                message = Some(reason);
            }
            // Whether it crashed or was stopped, what it left in its process
            // group goes too, and the scope record stays until it has, so a
            // restart meanwhile still finds it. Processes it detached with
            // `setsid` keep running.
            #[cfg(unix)]
            if let Some(group) = process_group {
                let record = scope.as_mut().map(|(_, record)| record.take());
                process_scope::stop_process_group(group, record);
            }
            // Ended by a signal it was not sent: say so when it was for memory.
            if status.is_none()
                && !kill.is_cancelled()
                && let Some((scope, _)) = &scope
                && let Some(reason) = scope.kill_reason().await
            {
                let ended = message.unwrap_or_else(|| "the process ended".to_owned());
                message = Some(format!("{ended}: {}", reason.explanation()));
            }
            drop(scope);
            ended.cancel();
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(2), stderr_done.cancelled())
                    .await;
            host.exited(&key, &process, status, message, &tail).await;
            reported.cancel();
        });
        Ok(())
    }

    /// Sends each line of the agent's standard output to the daemon until
    /// it ends or the process is killed.
    async fn relay_output(
        &self,
        key: &AgentRef,
        stdout: tokio::process::ChildStdout,
        tail: &DiagnosticTail,
    ) -> Result<(), String> {
        let kill = lock(&self.processes)
            .get(key)
            .map(|process| process.kill.clone())
            .unwrap_or_default();
        let mut lines = BufReader::new(stdout);
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = tokio::select! {
                () = kill.cancelled() => return Ok(()),
                read = read_line(&mut lines, &mut line) => read,
            };
            if !read.map_err(|error| format!("reading the agent's stdout: {error}"))? {
                return Ok(());
            }
            let text = String::from_utf8_lossy(&line);
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            match serde_json::from_str::<serde_json::Value>(text) {
                Ok(message) => {
                    let params = AgentMessageParams {
                        agent: key.agent.clone(),
                        process: key.process.clone(),
                        message,
                    };
                    self.peer
                        .notify(method::AGENT_MESSAGE, &params)
                        .await
                        .map_err(|error| format!("relaying the agent's output: {error}"))?;
                }
                // Only protocol messages belong on standard output; anything
                // else is kept with the diagnostics.
                Err(_) => tail.push_line(text),
            }
        }
    }

    async fn exited(
        &self,
        key: &AgentRef,
        process: &Arc<AgentProcess>,
        status: Option<i32>,
        message: Option<String>,
        tail: &DiagnosticTail,
    ) {
        {
            let mut processes = lock(&self.processes);
            if processes
                .get(key)
                .is_some_and(|current| Arc::ptr_eq(current, process))
            {
                processes.remove(key);
            }
        }
        for bridge in std::mem::take(&mut *lock(&process.bridges)) {
            self.close_bridge(&bridge);
        }
        if self.stop.is_cancelled() {
            return;
        }
        let _ = self
            .peer
            .notify(
                method::AGENT_EXITED,
                &AgentExitedParams {
                    agent: key.agent.clone(),
                    process: key.process.clone(),
                    status,
                    message,
                    stderr: tail.text().unwrap_or_default(),
                },
            )
            .await;
    }

    /// Kills the agent's process group and answers once it is gone and its
    /// `agent/exited` sent, so a daemon that stops its agents and then exits
    /// leaves none behind, and one that starts the agent again does not take
    /// the old process's exit for the new one's.
    async fn stop_agent(&self, key: &AgentRef) {
        let reported = lock(&self.processes).get(key).map(|process| {
            process.kill.cancel();
            process.reported.clone()
        });
        if let Some(reported) = reported {
            let _ = tokio::time::timeout(STOP_WAIT, reported.cancelled()).await;
        }
    }

    /// Kills every agent's process group and waits until each is gone, as
    /// the runtime stops: a runtime process that returned before its
    /// agents were killed would leave them running.
    pub(crate) async fn stop_all(&self) {
        let ended = lock(&self.processes)
            .values()
            .map(|process| {
                process.kill.cancel();
                process.ended.clone()
            })
            .collect::<Vec<_>>();
        for ended in ended {
            let _ = tokio::time::timeout(STOP_WAIT, ended.cancelled()).await;
        }
    }

    fn open_bridge(self: &Arc<Self>, key: &AgentRef) -> Result<AgentMcpOpenResult, RpcError> {
        let agent = key.agent.as_str();
        let process = lock(&self.processes)
            .get(key)
            .cloned()
            .ok_or_else(|| agent_error(agent, format!("ACP agent `{agent}` is not running")))?;
        let listener = BridgeListener::bind().map_err(|error| {
            agent_error(agent, format!("failed to open a bridge socket: {error}"))
        })?;
        let bridge_id = format!("b{}", self.next_bridge.fetch_add(1, Ordering::Relaxed));
        let mut command = self.bridge_command.clone();
        command.extend(["--socket".to_owned(), listener.path().to_owned()]);
        let close = process.kill.child_token();
        let bridge = Arc::new(Bridge {
            connections: Mutex::default(),
            close: close.clone(),
        });
        lock(&self.bridges).insert(bridge_id.clone(), Arc::clone(&bridge));
        lock(&process.bridges).push(bridge_id.clone());
        let host = Arc::clone(self);
        let id = bridge_id.clone();
        tokio::spawn(async move {
            let mut next_connection = 1_u64;
            loop {
                let stream = tokio::select! {
                    () = close.cancelled() => break,
                    stream = listener.accept() => stream,
                };
                let Ok(stream) = stream else {
                    break;
                };
                let connection = next_connection;
                next_connection += 1;
                let (sender, receiver) = mpsc::unbounded_channel();
                lock(&bridge.connections).insert(connection, sender);
                tokio::spawn(Arc::clone(&host).serve_connection(
                    id.clone(),
                    Arc::clone(&bridge),
                    connection,
                    stream,
                    receiver,
                ));
            }
            drop(listener);
            lock(&host.bridges).remove(&id);
        });
        Ok(AgentMcpOpenResult {
            bridge: bridge_id,
            command,
        })
    }

    async fn serve_connection(
        self: Arc<Self>,
        bridge_id: String,
        bridge: Arc<Bridge>,
        connection: u64,
        stream: Box<dyn BridgeStream>,
        mut outgoing: mpsc::UnboundedReceiver<String>,
    ) {
        let (read, mut write) = tokio::io::split(stream);
        let close = bridge.close.clone();
        let writer = async {
            while let Some(line) = outgoing.recv().await {
                if write.write_all(line.as_bytes()).await.is_err()
                    || write.write_all(b"\n").await.is_err()
                    || write.flush().await.is_err()
                {
                    break;
                }
            }
        };
        let reader = async {
            let mut lines = BufReader::new(read);
            let mut line = Vec::new();
            loop {
                line.clear();
                match read_line(&mut lines, &mut line).await {
                    Ok(true) => {}
                    Ok(false) | Err(_) => break,
                }
                let text = String::from_utf8_lossy(&line);
                let Ok(message) = serde_json::from_str::<serde_json::Value>(text.trim()) else {
                    continue;
                };
                let params = AgentMcpParams {
                    bridge: bridge_id.clone(),
                    connection,
                    message,
                };
                if self.peer.notify(method::AGENT_MCP, &params).await.is_err() {
                    break;
                }
            }
        };
        tokio::select! {
            () = close.cancelled() => {}
            () = writer => {}
            () = reader => {}
        }
        lock(&bridge.connections).remove(&connection);
        if !self.stop.is_cancelled() {
            let _ = self
                .peer
                .notify(
                    method::AGENT_MCP_CLOSED,
                    &AgentMcpClosedParams {
                        bridge: bridge_id,
                        connection,
                    },
                )
                .await;
        }
    }

    fn close_bridge(&self, bridge: &str) {
        if let Some(bridge) = lock(&self.bridges).remove(bridge) {
            bridge.close.cancel();
        }
    }
}

fn json_empty() -> serde_json::Value {
    serde_json::to_value(Empty {}).expect("an empty object serializes")
}

/// The declarations by ID, each checked as the daemon's configuration
/// checks them.
fn validated(agents: Vec<AcpAgentSettings>) -> Result<BTreeMap<String, AcpAgentSettings>, String> {
    let mut by_id = BTreeMap::new();
    for agent in agents {
        if cookie_agent_protocol::AgentId::new(agent.id.as_str()).is_err() {
            return Err(format!("ACP agent ID `{}` is not an agent ID", agent.id));
        }
        if agent.command.first().is_none_or(String::is_empty) {
            return Err(format!("ACP agent `{}` has no command", agent.id));
        }
        if by_id.insert(agent.id.clone(), agent).is_some() {
            return Err("an ACP agent is declared twice".to_owned());
        }
    }
    Ok(by_id)
}

/// Reads one line into `line`, without its terminator; `false` at the end
/// of input. A line longer than [`MAX_LINE_BYTES`] is an error.
async fn read_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    line: &mut Vec<u8>,
) -> std::io::Result<bool> {
    let mut limited = reader.take(MAX_LINE_BYTES as u64 + 1);
    let read = limited.read_until(b'\n', line).await?;
    if read == 0 {
        return Ok(false);
    }
    if line.len() > MAX_LINE_BYTES {
        return Err(std::io::Error::other("line exceeds the frame bound"));
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    Ok(true)
}

async fn write_lines(
    mut stdin: tokio::process::ChildStdin,
    mut lines: mpsc::UnboundedReceiver<String>,
    kill: CancellationToken,
) {
    loop {
        let line = tokio::select! {
            () = kill.cancelled() => return,
            line = lines.recv() => line,
        };
        let Some(line) = line else {
            return;
        };
        if stdin.write_all(line.as_bytes()).await.is_err()
            || stdin.write_all(b"\n").await.is_err()
            || stdin.flush().await.is_err()
        {
            return;
        }
    }
}

/// Reads the agent's stderr into `tail` line by line.
async fn capture_stderr(
    stderr: tokio::process::ChildStderr,
    tail: DiagnosticTail,
    done: CancellationToken,
) {
    let mut lines = BufReader::new(stderr);
    let mut line = Vec::new();
    loop {
        line.clear();
        match read_line(&mut lines, &mut line).await {
            Ok(true) => tail.push_line(&String::from_utf8_lossy(&line)),
            Ok(false) | Err(_) => break,
        }
    }
    done.cancel();
}

/// Waits for the agent to exit, stopping its process group when `kill` is
/// cancelled first: `SIGTERM`, then `SIGKILL` once
/// [`process_scope::STOP_GRACE`] has passed. Returns its exit code, or why
/// it has none.
async fn wait_for(
    mut child: Box<dyn ChildWrapper>,
    kill: &CancellationToken,
) -> (Option<i32>, Option<String>) {
    let status = tokio::select! {
        // The group wrapper can also wait for descendants. Only wait for
        // the leader: stop_process_group handles the rest after the drain.
        status = child.inner_mut().wait() => status,
        () = kill.cancelled() => {
            #[cfg(unix)]
            let _ = child.signal(libc::SIGTERM);
            #[cfg(unix)]
            let ended = tokio::time::timeout(process_scope::STOP_GRACE, child.inner_mut().wait())
                .await
                .ok();
            #[cfg(not(unix))]
            let ended = None;
            let status = match ended {
                Some(status) => status,
                None => {
                    let _ = child.start_kill();
                    child.inner_mut().wait().await
                }
            };
            return (
                status.ok().and_then(|status| status.code()),
                Some("stopped".to_owned()),
            );
        }
    };
    match status {
        Ok(status) => (
            status.code(),
            status
                .code()
                .is_none()
                .then(|| format!("the process ended ({status})")),
        ),
        Err(error) => (
            None,
            Some(format!("waiting for the process failed: {error}")),
        ),
    }
}
