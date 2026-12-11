//! Two real dial-in runtimes and a loopback TCP proxy. The proxy counts HTTP
//! attempts without inspecting credentials or changing WebSocket framing.
use super::*;
use std::{
    io,
    net::SocketAddr,
    sync::{OnceLock, atomic::AtomicUsize},
};
use tokio::{
    io::{
        AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _,
        BufReader,
    },
    net,
    sync::watch,
    task::JoinHandle,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

const RUNTIME_IDS: [&str; 2] = ["sourcepc", "destpc"];
const UPLOAD_PREFIX: u64 = 1024 * 1024;

pub(super) struct Pair {
    pub(super) fixture: Fixture,
    pub(super) session: SessionId,
    pub(super) source_dir: PathBuf,
    pub(super) destination_dir: PathBuf,
    pub(super) source_machine: String,
    pub(super) destination_machine: String,
    server: Arc<cookie_agent_server::Server>,
    listener: cookie_agent_server::RunningServer,
    children: Vec<tokio::process::Child>,
    proxy: JoinHandle<()>,
    observations: Arc<Observed>,
}

#[derive(Default)]
struct Observed {
    gets: AtomicUsize,
    puts: AtomicUsize,
    refuse_get: AtomicBool,
    cut_put: AtomicBool,
    pause_uploads: OnceLock<watch::Sender<PauseState>>,
    commit_fault: Option<Arc<CommitAckFault>>,
}

#[derive(Clone, Copy, Default)]
struct PauseState {
    waiting: usize,
    released: bool,
}

/// Keeps PUT bodies open after forwarding a prefix. Drop releases them
/// even if an assertion fails, without affecting any control connection.
pub(super) struct PausedUploads(watch::Sender<PauseState>);

impl PausedUploads {
    pub(super) async fn wait_for(&self, count: usize) {
        self.0
            .subscribe()
            .wait_for(|state| state.waiting >= count)
            .await
            .unwrap();
    }
}

impl Drop for PausedUploads {
    fn drop(&mut self) {
        self.0.send_modify(|state| state.released = true);
    }
}

#[derive(Default)]
pub(super) struct CommitAckFault {
    withholding_reply: CancellationToken,
    disconnect: CancellationToken,
    commits: AtomicUsize,
}

impl CommitAckFault {
    pub(super) async fn wait_until_withholding(&self) {
        self.withholding_reply.cancelled().await;
    }

    pub(super) fn sever_control_connection(&self) {
        self.disconnect.cancel();
    }

    pub(super) fn commit_attempts(&self) -> usize {
        self.commits.load(Ordering::Relaxed)
    }
}

impl Pair {
    pub(super) async fn start() -> Self {
        Self::with_runtime(env!("CARGO_BIN_EXE_cookie").as_ref(), Duration::ZERO).await
    }

    pub(super) async fn with_lost_commit_ack() -> (Self, Arc<CommitAckFault>) {
        let fault = Arc::new(CommitAckFault::default());
        let pair = Self::start_proxy(
            env!("CARGO_BIN_EXE_cookie").as_ref(),
            Duration::ZERO,
            Some(fault.clone()),
        )
        .await;
        (pair, fault)
    }

    pub(super) async fn with_runtime(runtime: &Path, latency: Duration) -> Self {
        Self::start_proxy(runtime, latency, None).await
    }

    async fn start_proxy(
        runtime: &Path,
        latency: Duration,
        commit_fault: Option<Arc<CommitAckFault>>,
    ) -> Self {
        let fixture = Fixture::new(30_000).await;
        let source_dir = fixture.remote_home.join("left");
        let destination_dir = fixture.remote_home.join("right");
        private_dir(&source_dir);
        private_dir(&destination_dir);
        let token = cookie_agent_server::generate_token().unwrap();
        let server = Arc::new(cookie_agent_server::Server::new(fixture.engine.clone()));
        let listener = server.clone().serve(0, token.clone()).await.unwrap();
        let upstream = listener.address();
        let front = net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = front.local_addr().unwrap();
        let observations = Arc::new(Observed {
            commit_fault,
            ..Observed::default()
        });
        let counters = observations.clone();
        let proxy = tokio::spawn(async move {
            let mut streams = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    result = front.accept() => {
                        let (stream, _) = result.unwrap();
                        let counters = counters.clone();
                        streams.spawn(async move { let _ = proxy_one(stream, upstream, latency, &counters).await; });
                    }
                    Some(_) = streams.join_next(), if !streams.is_empty() => {}
                }
            }
        });
        let mut children = Vec::new();
        for id in RUNTIME_IDS {
            let child = tokio::process::Command::new(runtime)
                .args(["runtime", "serve", "--daemon"])
                .arg(format!("ws://{address}/ws"))
                .args(["--id", id, "--token", token.as_str()])
                .env("HOME", &fixture.remote_home)
                .env("COOKIE_AGENT_TEST_MACHINE_ID", format!("{id}-machine"))
                .env_remove("COOKIE_DAEMON_TOKEN")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::inherit())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            children.push(child);
        }
        eventually(WAIT, "both runtimes dialed in", || {
            RUNTIME_IDS.iter().all(|id| {
                fixture
                    .engine
                    .runtime_templates()
                    .iter()
                    .any(|r| r.runtime_id == *id && r.listing.connected)
            })
        })
        .await;
        let session = Self::create_session(&fixture, &source_dir, &destination_dir).await;
        let [source_machine, destination_machine] =
            RUNTIME_IDS.map(|id| fixture.engine.runtime_machine(id).unwrap().to_string());
        assert_ne!(source_machine, destination_machine);
        Self {
            fixture,
            session,
            source_dir,
            destination_dir,
            source_machine,
            destination_machine,
            server,
            listener,
            children,
            proxy,
            observations,
        }
    }

    async fn create_session(fixture: &Fixture, source: &Path, destination: &Path) -> SessionId {
        fixture
            .engine
            .create_session_with_permissions(
                Fixture::selection(),
                Some(PermissionMode::Yolo),
                vec![],
                SessionRuntimes {
                    runtimes: Some(
                        RUNTIME_IDS
                            .into_iter()
                            .zip([source, destination])
                            .map(|(id, dir)| SessionRuntimeRequest {
                                runtime_id: id.into(),
                                capability: None,
                                workspace: Some(dir.to_str().unwrap().into()),
                            })
                            .collect(),
                    ),
                    global: true,
                    cwd: None,
                },
            )
            .await
            .unwrap()
            .session_id
    }

    pub(super) async fn new_session(&self) -> SessionId {
        Self::create_session(&self.fixture, &self.source_dir, &self.destination_dir).await
    }

    pub(super) fn enqueue_copy(&self, from: &str, to: &str, overwrite: bool) {
        let args = serde_json::json!({
            "from": {"machine": &self.source_machine, "path": from},
            "to": {"machine": &self.destination_machine, "path": to},
            "overwrite": overwrite,
        });
        self.fixture.model.enqueue(tool_call("transfer", &args));
    }

    pub(super) async fn copy(&self, from: &str, to: &str, overwrite: bool) -> String {
        self.enqueue_copy(from, to, overwrite);
        self.fixture.model.enqueue(final_answer("done"));
        self.fixture.run(self.session, "transfer the file").await;
        self.fixture
            .model
            .requests()
            .pop()
            .expect("the model saw the tool result")
    }

    pub(super) fn http_legs(&self) -> (usize, usize) {
        (
            self.observations.puts.load(Ordering::Relaxed),
            self.observations.gets.load(Ordering::Relaxed),
        )
    }
    pub(super) fn fail_next_get(&self) {
        self.observations.refuse_get.store(true, Ordering::Relaxed);
    }
    pub(super) fn interrupt_next_upload(&self) {
        self.observations.cut_put.store(true, Ordering::Relaxed);
    }
    pub(super) fn pause_uploads(&self) -> PausedUploads {
        let (gate, _) = watch::channel(PauseState::default());
        assert!(self.observations.pause_uploads.set(gate.clone()).is_ok());
        PausedUploads(gate)
    }
    #[cfg(target_os = "linux")]
    pub(super) fn runtime_pids(&self) -> impl Iterator<Item = u32> + '_ {
        self.children.iter().filter_map(|child| child.id())
    }
    pub(super) async fn shutdown(mut self) {
        for child in &mut self.children {
            let _ = child.kill().await;
        }
        self.proxy.abort();
        let _ = self.proxy.await;
        self.server.shutdown();
        self.listener.wait().await;
        self.fixture.engine.shutdown().await;
    }
}

async fn proxy_one(
    stream: net::TcpStream,
    addr: SocketAddr,
    latency: Duration,
    counters: &Observed,
) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let mut peer = BufReader::new(stream);
    let mut head = Vec::new();
    let (mut get, mut put, mut destination_control) = (false, false, false);
    loop {
        let start = head.len();
        if peer.read_until(b'\n', &mut head).await? == 0 || head.len() > 16384 {
            return Ok(());
        }
        if start == 0 {
            get = head.starts_with(b"GET /_cookie/transfer ");
            put = head.starts_with(b"PUT /_cookie/transfer ");
            destination_control = head.starts_with(b"GET /runtime?id=destpc ");
        }
        if &head[start..] == b"\r\n" {
            break;
        }
    }
    if get {
        counters.gets.fetch_add(1, Ordering::Relaxed);
        if counters.refuse_get.swap(false, Ordering::Relaxed) {
            peer.get_mut().write_all(b"HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").await?;
            return Ok(());
        }
    }
    if put {
        counters.puts.fetch_add(1, Ordering::Relaxed);
    }
    let mut upstream = net::TcpStream::connect(addr).await?;
    upstream.set_nodelay(true)?;
    if !latency.is_zero() {
        tokio::time::sleep(latency).await;
    }
    // One HTTP operation per connection makes every request observable, even
    // when reqwest would otherwise reuse an idle socket. Leave WS unchanged.
    if put || get {
        head.truncate(head.len() - 2);
        head.extend_from_slice(b"Connection: close\r\n\r\n");
    }
    upstream.write_all(&head).await?;
    if put && counters.cut_put.swap(false, Ordering::Relaxed) {
        tokio::io::copy(&mut peer.take(UPLOAD_PREFIX), &mut upstream).await?;
        tokio::time::sleep(Duration::from_millis(100)).await;
        return Ok(());
    }
    if put && let Some(gate) = counters.pause_uploads.get() {
        let mut state = gate.subscribe();
        if !state.borrow_and_update().released {
            let forwarded =
                tokio::io::copy(&mut (&mut peer).take(UPLOAD_PREFIX), &mut upstream).await?;
            if forwarded != UPLOAD_PREFIX {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "short paused upload",
                ));
            }
            gate.send_modify(|state| state.waiting += 1);
            tokio::time::timeout(WAIT, state.wait_for(|state| state.released))
                .await?
                .map_err(io::Error::other)?;
        }
    }
    let (cr, cw) = tokio::io::split(peer);
    let (sr, sw) = upstream.into_split();
    if destination_control && let Some(fault) = &counters.commit_fault {
        return lose_commit_ack(cr, sw, sr, cw, fault).await;
    }
    tokio::try_join!(delay_pipe(cr, sw, latency), delay_pipe(sr, cw, latency))?;
    Ok(())
}

/// In the lost-ack test only, watch for the commit method in the server's
/// unmasked WS stream. Turn off reverse forwarding *before* the runtime
/// gets the full request. This avoids racing a loopback ACK against a kill
/// after the file appears, and doesn't parse or retain runtime replies.
async fn lose_commit_ack(
    from_runtime: impl AsyncRead + Unpin,
    to_daemon: impl AsyncWrite + Unpin,
    mut from_daemon: impl AsyncRead + Unpin,
    mut to_runtime: impl AsyncWrite + Unpin,
    fault: &CommitAckFault,
) -> io::Result<()> {
    let filter_reply = async {
        if fault.disconnect.is_cancelled() {
            // Let the runtime reconnect. Keep watching outbound commits in
            // case a regression retries with its new control connection.
            return delay_pipe(from_runtime, to_daemon, Duration::ZERO).await;
        }
        tokio::select! {
            biased;
            () = fault.withholding_reply.cancelled() => std::future::pending().await,
            result = delay_pipe(from_runtime, to_daemon, Duration::ZERO) => result,
        }
    };
    let watch_request = async {
        const METHOD: &[u8] = b"\"method\":\"fs/write_commit\"";
        const SUFFIX: usize = METHOD.len() - 1;
        let mut buf = [0; 8192 + SUFFIX];
        let mut carried = 0;
        loop {
            let n = from_daemon.read(&mut buf[carried..]).await?;
            if n == 0 {
                return to_runtime.shutdown().await;
            }
            let end = carried + n;
            let commits = buf[..end]
                .windows(METHOD.len())
                .filter(|chunk| *chunk == METHOD)
                .count();
            if commits > 0 {
                fault.commits.fetch_add(commits, Ordering::Relaxed);
                fault.withholding_reply.cancel();
            }
            to_runtime.write_all(&buf[carried..end]).await?;
            carried = end.min(SUFFIX);
            buf.copy_within(end - carried..end, 0);
        }
    };
    let drive = async {
        tokio::try_join!(filter_reply, watch_request)?;
        Ok(())
    };
    if fault.disconnect.is_cancelled() {
        drive.await
    } else {
        tokio::select! {
            biased;
            () = fault.disconnect.cancelled() => Ok(()),
            result = drive => result,
        }
    }
}

/// Give each block an arrival time. Delaying a sequential read→sleep→write
/// loop would throttle throughput per block rather than model link latency.
async fn delay_pipe(
    mut r: impl AsyncRead + Unpin,
    mut w: impl AsyncWrite + Unpin,
    delay: Duration,
) -> io::Result<()> {
    if delay.is_zero() {
        tokio::io::copy(&mut r, &mut w).await?;
        return w.shutdown().await;
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let read = async move {
        loop {
            let mut buf = vec![0; 64 * 1024];
            let n = r.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            buf.truncate(n);
            if tx.send((Instant::now() + delay, buf)).await.is_err() {
                break;
            }
        }
        Ok::<_, io::Error>(())
    };
    let write = async move {
        while let Some((ready, bytes)) = rx.recv().await {
            tokio::time::sleep_until(ready).await;
            w.write_all(&bytes).await?;
        }
        w.shutdown().await
    };
    tokio::try_join!(read, write)?;
    Ok(())
}
