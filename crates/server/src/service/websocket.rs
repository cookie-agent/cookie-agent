use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::Path,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use axum::{
    Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::SinkExt as _;
use subtle::ConstantTimeEq;
use tokio::net::{TcpListener, TcpStream};
use yawc::{Frame, HttpWebSocket, IncomingUpgrade, OpCode, Options, close::CloseCode};
use zeroize::Zeroizing;

use super::{
    DaemonListener, NativeTransferListener, RunningServer, Server, ServerError, ServerSlot, Shared,
};
use cookie_agent_protocol::{
    MAX_WEBSOCKET_MESSAGE_BYTES, MessageFrame, MessageStream, TransportError,
};
use cookie_agent_protocol_transport::Authentication;

/// A close frame's code and reason.
#[derive(Clone, Debug)]
struct CloseFrame {
    code: u16,
    reason: String,
}

impl CloseFrame {
    fn normal() -> Self {
        Self {
            code: u16::from(CloseCode::Normal),
            reason: String::new(),
        }
    }
}

/// Messages smaller than this go out uncompressed: deflating them saves
/// next to nothing.
const COMPRESSION_THRESHOLD_BYTES: usize = 256;

/// How every upgrade on `/ws` and `/runtime` is set up: messages up to
/// [`MAX_WEBSOCKET_MESSAGE_BYTES`], and `permessage-deflate` when the
/// other end offers it, as every browser does. At deflate's fastest level:
/// on real transcripts it sends 3.4 times fewer bytes, against 4.5 at the
/// default level, for a fraction of the CPU a busy daemon cannot spare.
pub(super) fn socket_options() -> Options {
    Options::default()
        .with_limits(MAX_WEBSOCKET_MESSAGE_BYTES, MAX_WEBSOCKET_MESSAGE_BYTES)
        .with_low_latency_compression()
        .with_compression_threshold(COMPRESSION_THRESHOLD_BYTES)
}

pub(super) struct WebSocketStream {
    socket: HttpWebSocket,
    /// The close frame this end closes with, once its handler has chosen
    /// it; a normal closure when there is none.
    closing: Option<tokio::sync::watch::Receiver<Option<CloseFrame>>>,
    /// Set when the daemon shuts down to restart, which the closing frame
    /// says.
    restarting: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// A client's stream pings once the connection has been quiet this
    /// long.
    ping_after: Option<Duration>,
    /// When a frame last went either way.
    active: tokio::time::Instant,
    /// When the daemon pinged a quiet connection that has sent nothing
    /// since.
    pinged: Option<tokio::time::Instant>,
}

/// How long a closing stream waits for its handler to choose the close
/// frame.
const CLOSE_CHOICE_WAIT: Duration = Duration::from_secs(1);

/// How long a client's connection may be quiet before the daemon pings it.
/// A browser cannot ping, but answers a ping with a pong, so a connection
/// to a quiet session still carries traffic: a proxy in front of the
/// daemon ends an idle one (a Cloudflare tunnel after 100 s), which the
/// page took for a lost daemon and reconnected.
const CLIENT_PING_AFTER: Duration = Duration::from_secs(30);

/// How long a pinged client has to send anything, a pong included, before
/// the daemon takes the connection for half-open and closes it: a client
/// that went away without a close (a laptop that slept, a dropped network)
/// otherwise stays connected for good.
const CLIENT_PONG_WAIT: Duration = Duration::from_secs(30);

/// [`CLIENT_PONG_WAIT`], or in a test what it set in milliseconds.
fn client_pong_wait() -> Duration {
    #[cfg(test)]
    {
        let millis = tests::PONG_WAIT_MS.load(std::sync::atomic::Ordering::Relaxed);
        if millis > 0 {
            return Duration::from_millis(millis);
        }
    }
    CLIENT_PONG_WAIT
}

/// [`CLIENT_PING_AFTER`], or in a test what it set in milliseconds.
fn client_ping_after() -> Duration {
    #[cfg(test)]
    {
        let millis = tests::PING_AFTER_MS.load(std::sync::atomic::Ordering::Relaxed);
        if millis > 0 {
            return Duration::from_millis(millis);
        }
    }
    CLIENT_PING_AFTER
}

impl WebSocketStream {
    /// A client's stream: it closes with a normal closure, or saying the
    /// daemon is restarting once `restarting` is set.
    pub(super) fn client(
        socket: HttpWebSocket,
        restarting: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self {
            socket,
            closing: None,
            restarting: Some(restarting),
            ping_after: Some(client_ping_after()),
            active: tokio::time::Instant::now(),
            pinged: None,
        }
    }

    /// A stream that closes with the frame sent on the returned sender,
    /// for a handler that learns how the connection ends only after the
    /// stream is handed on.
    fn choosing_close(
        socket: HttpWebSocket,
    ) -> (Self, tokio::sync::watch::Sender<Option<CloseFrame>>) {
        let (choice, closing) = tokio::sync::watch::channel(None);
        (
            Self {
                socket,
                closing: Some(closing),
                restarting: None,
                ping_after: None,
                active: tokio::time::Instant::now(),
                pinged: None,
            },
            choice,
        )
    }

    /// The frame this end closes with.
    async fn close_frame(&mut self) -> CloseFrame {
        if self
            .restarting
            .as_ref()
            .is_some_and(|restarting| restarting.load(std::sync::atomic::Ordering::Acquire))
        {
            return CloseFrame {
                code: cookie_agent_protocol::RESTART_CLOSE_CODE,
                reason: cookie_agent_protocol::RESTART_CLOSE_REASON.into(),
            };
        }
        let Some(closing) = &mut self.closing else {
            return CloseFrame::normal();
        };
        match tokio::time::timeout(CLOSE_CHOICE_WAIT, closing.wait_for(Option::is_some)).await {
            Ok(Ok(chosen)) => chosen.clone().unwrap_or_else(CloseFrame::normal),
            _ => CloseFrame::normal(),
        }
    }
}

#[async_trait]
impl MessageStream for WebSocketStream {
    async fn send(&mut self, frame: MessageFrame) -> Result<(), TransportError> {
        self.active = tokio::time::Instant::now();
        self.socket
            .send(Frame::text(frame.into_text()?))
            .await
            .map_err(|error| TransportError::Other(error.to_string()))
    }

    async fn recv(&mut self) -> Result<Option<MessageFrame>, TransportError> {
        loop {
            let frame = match self.ping_after {
                Some(ping_after) => {
                    let due = match self.pinged {
                        Some(pinged) => pinged + client_pong_wait(),
                        None => self.active + ping_after,
                    };
                    tokio::select! {
                        frame = self.socket.next_frame() => Some(frame),
                        () = tokio::time::sleep_until(due) => None,
                    }
                }
                None => Some(self.socket.next_frame().await),
            };
            let now = tokio::time::Instant::now();
            self.active = now;
            let Some(frame) = frame else {
                if self.pinged.is_some() {
                    return Err(TransportError::Other(format!(
                        "the client did not answer a ping within {}",
                        cookie_agent_protocol::diagnostics::duration(client_pong_wait())
                    )));
                }
                self.socket
                    .send(Frame::ping(Vec::new()))
                    .await
                    .map_err(|error| TransportError::Other(error.to_string()))?;
                self.pinged = Some(now);
                continue;
            };
            self.pinged = None;
            match frame {
                Ok(frame) => match frame.opcode() {
                    OpCode::Text => {
                        return Ok(Some(MessageFrame::Bytes(frame.into_payload())));
                    }
                    OpCode::Close => return closed(&frame),
                    _ => {}
                },
                Err(error) if error.is_closed() => return Ok(None),
                Err(error) => return Err(TransportError::Other(error.to_string())),
            }
        }
    }

    /// Sends a close frame, a normal closure unless the handler chose
    /// another, and waits for the other end's answer. When the other end
    /// closed first, sending fails and reading on finds the connection
    /// closed.
    async fn close(&mut self) {
        let frame = self.close_frame().await;
        #[cfg(debug_assertions)]
        if let Some(delay) = test_close_delay() {
            tokio::time::sleep(delay).await;
        }
        let _ = self
            .socket
            .send(Frame::close(CloseCode::from(frame.code), frame.reason))
            .await;
        while self.socket.next_frame().await.is_ok() {}
    }
}

/// A delay before every close frame, from `COOKIE_AGENT_TEST_CLOSE_DELAY_MS`
/// in debug builds: a test makes closing slow to prove the daemon waits for
/// its close frames before it exits or restarts.
#[cfg(debug_assertions)]
fn test_close_delay() -> Option<Duration> {
    static DELAY: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *DELAY.get_or_init(|| {
        std::env::var("COOKIE_AGENT_TEST_CLOSE_DELAY_MS")
            .ok()?
            .parse()
            .ok()
            .map(Duration::from_millis)
    })
}

/// What a close frame the other end sent means: a normal closure (1000),
/// going away (1001), or a frame without a code ends the connection
/// cleanly; any other code ends it with that code and its reason.
fn closed(frame: &Frame) -> Result<Option<MessageFrame>, TransportError> {
    let Some(code) = frame.close_code().map(u16::from) else {
        return Ok(None);
    };
    if code == u16::from(CloseCode::Normal) || code == u16::from(CloseCode::Away) {
        return Ok(None);
    }
    match frame.close_reason().ok().flatten() {
        None | Some("") => Err(TransportError::Other(format!(
            "the other end closed the connection with code {code}"
        ))),
        Some(reason) => Err(TransportError::Other(format!(
            "the other end closed the connection with code {code}: {reason}"
        ))),
    }
}

/// How long a client gets to finish its TLS handshake.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// The TLS identity a daemon serves `wss` with.
pub type TlsConfig = Arc<rustls::ServerConfig>;

/// The TLS identity a daemon serves `wss` with, from PEM files.
pub fn load_tls(cert: &Path, key: &Path) -> Result<TlsConfig, ServerError> {
    use rustls_pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _};
    let failed = |path: &Path, reason: String| ServerError::Tls {
        path: path.to_owned(),
        reason,
    };
    let chain = CertificateDer::pem_file_iter(cert)
        .map_err(|error| failed(cert, error.to_string()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| failed(cert, error.to_string()))?;
    if chain.is_empty() {
        return Err(failed(cert, "holds no certificate".into()));
    }
    let key_der =
        PrivateKeyDer::from_pem_file(key).map_err(|error| failed(key, error.to_string()))?;
    rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(chain, key_der)
        .map(Arc::new)
        .map_err(|error| failed(cert, error.to_string()))
}

/// The daemon's native listener: clients on `/ws`, dial-in runtimes on
/// `/runtime`, the HTTP transfer relay, and browser routes. `server` may
/// still be empty while the daemon starts.
fn router(
    shared: Arc<Shared>,
    server: ServerSlot,
    token: Arc<Zeroizing<String>>,
    tls: bool,
) -> Router {
    *shared
        .page_ticket
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some(super::plugin_pages::page_ticket(token.as_str()));
    let _ = shared.token.set(Arc::clone(&token));
    Router::new()
        .route("/ws", get(websocket_upgrade))
        .route("/runtime", get(runtime_upgrade))
        .merge(super::transfer_route::routes())
        .route(
            "/plugins/{*path}",
            axum::routing::any(super::plugin_pages::plugin_pages),
        )
        .route(
            "/s/{*path}",
            axum::routing::any(super::share_pages::share_pages),
        )
        .route(
            "/f/{*path}",
            axum::routing::any(super::content_pages::content_pages),
        )
        .route(
            "/m/{*path}",
            axum::routing::any(super::files_pages::files_pages),
        )
        .route(
            "/push-events/{session}",
            axum::routing::any(super::push_events::push_events),
        )
        .route(
            "/p/{*path}",
            axum::routing::any(super::forward_pages::forward_pages),
        )
        .route(
            "/hooks/{token}",
            axum::routing::any(super::webhook_route::receive),
        )
        .merge(super::public::check_route())
        .fallback(super::page::page)
        .with_state(WebSocketState {
            shared,
            server,
            token,
            tls,
        })
}

/// Binds `address` and serves `router` there, over TLS with `tls`, until
/// `stop`.
async fn listen(
    router: Router,
    address: SocketAddr,
    tls: Option<Arc<rustls::ServerConfig>>,
    shared: &Arc<Shared>,
    native_server: Option<&ServerSlot>,
    stop: tokio_util::sync::CancellationToken,
) -> Result<RunningServer, ServerError> {
    let listener = TcpListener::bind(address)
        .await
        .map_err(ServerError::Listen)?;
    let address = listener.local_addr().map_err(ServerError::Listen)?;
    let native = native_server.map(|server| NativeTransferListener::register(shared, server));
    let stopped = stop.clone();
    let stopping = async move {
        stopped.cancelled().await;
        // Disable new relays and cancel any live ones before axum waits for
        // connections to close; the relay bodies may be awaiting each other.
        drop(native);
    };
    let task = match tls {
        None => tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<PeerAddress>(),
            )
            .with_graceful_shutdown(stopping)
            .await;
        }),
        Some(tls) => {
            let listener = TlsListener::start(listener, tls, stop);
            tokio::spawn(async move {
                let _ = axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<PeerAddress>(),
                )
                .with_graceful_shutdown(stopping)
                .await;
            })
        }
    };
    Ok(RunningServer {
        address,
        task,
        connections: Arc::clone(&shared.connections),
    })
}

/// The public listener's routes (`[public] listen`): the public paths and
/// nothing else: share links (`/s/…`, `docs/site/specs/share-links.md`
/// section 6.2) and webhooks (`/hooks/…`, `docs/site/specs/webhooks.md`
/// section 5).
fn public_router(shared: Arc<Shared>, server: ServerSlot, token: Arc<Zeroizing<String>>) -> Router {
    Router::new()
        .route(
            "/s/{*path}",
            axum::routing::any(super::share_pages::share_pages),
        )
        .route(
            "/hooks/{token}",
            axum::routing::any(super::webhook_route::receive),
        )
        .merge(super::public::check_route())
        .fallback(super::share_pages::not_shared)
        .with_state(WebSocketState {
            shared,
            server,
            token,
            tls: false,
        })
}

/// Serves the public paths and nothing else on `address`, over plain HTTP,
/// for a tunnel to point at (`[public] listen`), until `stop`. Links answer
/// as gone until `server` holds the server.
pub(super) async fn serve_public(
    shared: &Arc<Shared>,
    server: &ServerSlot,
    address: SocketAddr,
    stop: tokio_util::sync::CancellationToken,
) -> Result<RunningServer, ServerError> {
    // The public routes never read the token; the state only carries one.
    let router = public_router(
        Arc::clone(shared),
        Arc::clone(server),
        Arc::new(Zeroizing::new(String::new())),
    );
    listen(router, address, None, shared, None, stop).await
}

impl DaemonListener {
    /// [`serve_public`] until the daemon stops, whatever the configuration
    /// says.
    #[cfg(test)]
    pub(crate) async fn serve_public_on(
        &self,
        address: SocketAddr,
    ) -> Result<RunningServer, ServerError> {
        let stop = self.shared.shutdown.clone();
        serve_public(&self.shared, &self.server, address, stop).await
    }

    /// Serves clients (`/ws`), dial-in runtimes (`/runtime`), and the web
    /// page on `address`, over TLS when `tls` is given, before the daemon
    /// is ready too: see [`DaemonListener`]. The file-transfer route uses
    /// its own per-transfer tickets instead of `token`.
    pub async fn serve_on(
        &self,
        address: SocketAddr,
        token: Zeroizing<String>,
        tls: Option<Arc<rustls::ServerConfig>>,
    ) -> Result<RunningServer, ServerError> {
        let router = router(
            Arc::clone(&self.shared),
            Arc::clone(&self.server),
            Arc::new(token),
            tls.is_some(),
        );
        listen(
            router,
            address,
            tls,
            &self.shared,
            Some(&self.server),
            self.shared.shutdown.clone(),
        )
        .await
    }
}

impl Server {
    /// Serves clients on the loopback `port`.
    pub async fn serve(
        self: Arc<Self>,
        port: u16,
        token: Zeroizing<String>,
    ) -> Result<RunningServer, ServerError> {
        self.serve_on(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
            token,
            None,
        )
        .await
    }

    /// Serves clients (`/ws`) and dial-in runtimes (`/runtime`) on
    /// `address`, over TLS when `tls` is given. Every connection presents
    /// `token`: a runtime in `Authorization`, a client there or in its
    /// handshake. A client may come from any web origin, or none: the
    /// token is the guard. The HTTP file-transfer route uses per-transfer
    /// tickets instead.
    pub async fn serve_on(
        self: Arc<Self>,
        address: SocketAddr,
        token: Zeroizing<String>,
        tls: Option<Arc<rustls::ServerConfig>>,
    ) -> Result<RunningServer, ServerError> {
        let shared = Arc::clone(&self.shared);
        let slot = Arc::new(std::sync::OnceLock::new());
        let _ = slot.set(self);
        listen(
            router(
                Arc::clone(&shared),
                Arc::clone(&slot),
                Arc::new(token),
                tls.is_some(),
            ),
            address,
            tls,
            &shared,
            Some(&slot),
            shared.shutdown.clone(),
        )
        .await
    }
}

/// Accepts TCP connections and hands them on once their TLS handshake is
/// done; handshakes run concurrently, so a slow client delays no other.
struct TlsListener {
    accepted: tokio::sync::mpsc::Receiver<(tokio_rustls::server::TlsStream<TcpStream>, SocketAddr)>,
    local: SocketAddr,
}

impl TlsListener {
    fn start(
        listener: TcpListener,
        tls: Arc<rustls::ServerConfig>,
        shutdown: tokio_util::sync::CancellationToken,
    ) -> Self {
        let local = listener
            .local_addr()
            .unwrap_or_else(|_| SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0));
        let (sender, accepted) = tokio::sync::mpsc::channel(64);
        let acceptor = tokio_rustls::TlsAcceptor::from(tls);
        tokio::spawn(async move {
            loop {
                let (stream, peer) = tokio::select! {
                    () = shutdown.cancelled() => return,
                    accepted = listener.accept() => match accepted {
                        Ok(accepted) => accepted,
                        Err(_) => {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            continue;
                        }
                    },
                };
                let acceptor = acceptor.clone();
                let sender = sender.clone();
                tokio::spawn(async move {
                    if let Ok(Ok(stream)) =
                        tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await
                    {
                        let _ = sender.send((stream, peer)).await;
                    }
                });
            }
        });
        Self { accepted, local }
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.accepted.recv().await {
            Some(accepted) => accepted,
            // The acceptor stopped with the daemon; nothing arrives again.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.local)
    }
}

/// The address a request's connection came from, for `X-Forwarded-For`.
#[derive(Clone, Copy, Debug)]
pub(super) struct PeerAddress(pub(super) SocketAddr);

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, TcpListener>>
    for PeerAddress
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, TcpListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, TlsListener>>
    for PeerAddress
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, TlsListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

#[derive(Clone)]
pub(super) struct WebSocketState {
    pub(super) shared: Arc<Shared>,
    pub(super) server: ServerSlot,
    pub(super) token: Arc<Zeroizing<String>>,
    /// The listener serves TLS.
    pub(super) tls: bool,
}

/// Refuses a runtime's request that carries a browser `Origin` or lacks
/// one of the daemon's tokens in `Authorization`, the client token or the
/// runtime token, saying why in the body. The tokens are the only gate: the
/// daemon listens where it is told to.
fn refused(headers: &HeaderMap, token: &str, runtime_token: Option<&str>) -> Option<Response> {
    if headers.contains_key(header::ORIGIN) {
        return Some(
            (
                StatusCode::FORBIDDEN,
                "a runtime's request must not carry an Origin header",
            )
                .into_response(),
        );
    }
    let accepted = authorized(headers, token)
        || runtime_token.is_some_and(|runtime_token| authorized(headers, runtime_token));
    (!accepted).then(|| {
        (
            StatusCode::UNAUTHORIZED,
            "the runtime token is missing or wrong",
        )
            .into_response()
    })
}

/// The HTTP status a refused dial-in is answered with; see
/// `cookie_agent_protocol::runtime_protocol::dial_in`.
fn dial_in_status(refusal: &cookie_agent_engine::DialInRefusal) -> StatusCode {
    use cookie_agent_engine::DialInRefusal;
    use cookie_agent_protocol::runtime_protocol::dial_in;
    let status = match refusal {
        DialInRefusal::InvalidId(_) => dial_in::STATUS_INVALID_ID,
        DialInRefusal::Reserved(_) | DialInRefusal::Configured(_) => dial_in::STATUS_FORBIDDEN,
        // A claim never fails to initialize: that comes after the upgrade.
        DialInRefusal::Connected(_) | DialInRefusal::Initialize(..) => dial_in::STATUS_CONNECTED,
    };
    StatusCode::from_u16(status).unwrap_or(StatusCode::FORBIDDEN)
}

/// How a client's upgrade request authenticates: with the token in
/// `Authorization`, or, without that header, in its handshake. Its `Origin`,
/// if any, plays no part; a wrong `Authorization` is refused.
fn client_authentication(
    headers: &HeaderMap,
    state: &WebSocketState,
) -> Result<Authentication, StatusCode> {
    if !headers.contains_key(header::AUTHORIZATION) {
        return Ok(Authentication::Token(Arc::clone(&state.token)));
    }
    if authorized(headers, state.token.as_str()) {
        Ok(Authentication::Authenticated)
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

async fn websocket_upgrade(
    State(state): State<WebSocketState>,
    headers: HeaderMap,
    upgrade: IncomingUpgrade,
) -> Response {
    let authentication = match client_authentication(&headers, &state) {
        Ok(authentication) => authentication,
        Err(refused) => return refused.into_response(),
    };
    let shared = state.shared;
    // Held until the connection has closed, from before the upgrade so a
    // shutdown also waits for a connection still upgrading.
    let open = shared.connections.subscribe();
    let Ok((response, upgraded)) = upgrade.upgrade(socket_options()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let server = state.server;
    tokio::spawn(async move {
        if let Ok(socket) = upgraded.await {
            let stream = WebSocketStream::client(socket, Arc::clone(&shared.restarting));
            let page_url = shared
                .page_url
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let share_url = shared
                .share_url
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            // Until the engine is ready, clients assume the protocol's
            // default.
            let default_permission_mode = server
                .get()
                .map(|server| server.engine.default_permission_mode());
            let _ = cookie_agent_protocol_transport::serve_starting(
                cookie_agent_protocol_transport::Startup {
                    server,
                    status: shared.board.subscribe(),
                    about: cookie_agent_protocol_transport::About {
                        engine_version: cookie_agent_engine::release::version().to_owned(),
                        page_url,
                        page_ticket: Some(super::plugin_pages::page_ticket(state.token.as_str())),
                        share_url,
                        default_permission_mode,
                        store_id: shared.store_id.get().cloned(),
                        web_build: cookie_agent_web_assets::build().map(str::to_owned),
                    },
                    guard: None,
                },
                stream,
                shared.shutdown.child_token(),
                authentication,
            )
            .await;
        }
        drop(open);
    });
    response.into_response()
}

#[derive(serde::Deserialize)]
struct RuntimeQuery {
    id: String,
}

/// A runtime dialing in as `id`: the daemon claims the ID, then initializes
/// the runtime and makes it the runtime of that ID. An ID it cannot take is
/// refused before the upgrade, with an HTTP status and the reason as the
/// body; a runtime that does not initialize sees the connection close with
/// code 1011 and the reason.
async fn runtime_upgrade(
    State(state): State<WebSocketState>,
    Query(query): Query<RuntimeQuery>,
    headers: HeaderMap,
    upgrade: IncomingUpgrade,
) -> Response {
    let runtime_token = state.shared.runtime_token.get().map(|token| token.as_str());
    if let Some(refused) = refused(&headers, state.token.as_str(), runtime_token) {
        return refused;
    }
    // A daemon that is starting takes runtimes once it is ready; they dial
    // again.
    let Some(server) = state.server.get() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "1")],
            "the daemon is starting",
        )
            .into_response();
    };
    let claim = match server.engine.claim_dial_in_runtime(&query.id) {
        Ok(claim) => claim,
        Err(refusal) => {
            log_dial_in_refusal(&refusal.to_string(), std::time::Instant::now());
            return (dial_in_status(&refusal), refusal.to_string()).into_response();
        }
    };
    let Ok((response, upgraded)) = upgrade.upgrade(socket_options()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    tokio::spawn(async move {
        // A claim dropped unaccepted frees the ID again.
        let Ok(socket) = upgraded.await else {
            return;
        };
        let (stream, choice) = WebSocketStream::choosing_close(socket);
        let frame = match claim.accept_with_transfer_relay(Box::new(stream)).await {
            Ok(()) => CloseFrame::normal(),
            Err(refusal) => {
                eprintln!("cookie-agent: {refusal}");
                CloseFrame {
                    code: cookie_agent_protocol::runtime_protocol::dial_in::CLOSE_INITIALIZE_FAILED,
                    reason: close_reason(&refusal.to_string()),
                }
            }
        };
        let _ = choice.send(Some(frame));
    });
    response.into_response()
}

/// How often one refusal of runtimes dialing in is logged again while it
/// repeats; the runtime list counts every one.
const REFUSAL_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Per refusal: when it was last logged, and how many came since.
static REFUSALS_LOGGED: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, u32)>>,
> = std::sync::LazyLock::new(Default::default);

/// Logs a refusal of a runtime dialing in at `now`: the first at once, then
/// at most one a minute while it repeats, with how many there were since.
fn log_dial_in_refusal(refusal: &str, now: std::time::Instant) {
    if let Some(line) = refusal_log_line(
        &mut REFUSALS_LOGGED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
        refusal,
        now,
    ) {
        eprintln!("{line}");
    }
}

/// The line to log for `refusal` at `now`, if any, given what was logged.
fn refusal_log_line(
    logged: &mut std::collections::HashMap<String, (std::time::Instant, u32)>,
    refusal: &str,
    now: std::time::Instant,
) -> Option<String> {
    match logged.get_mut(refusal) {
        Some((at, quiet)) if now.duration_since(*at) < REFUSAL_LOG_INTERVAL => {
            *quiet += 1;
            None
        }
        Some((at, quiet)) => {
            let since = std::mem::take(quiet);
            *at = now;
            Some(if since == 0 {
                format!("cookie-agent: refused a runtime dialing in: {refusal}")
            } else {
                format!(
                    "cookie-agent: refused a runtime dialing in: {refusal} ({} more since it was last logged)",
                    since
                )
            })
        }
        None => {
            // Forget refusals that stopped, so the map stays small.
            logged.retain(|_, (at, _)| now.duration_since(*at) < REFUSAL_LOG_INTERVAL * 60);
            logged.insert(refusal.to_owned(), (now, 0));
            Some(format!(
                "cookie-agent: refused a runtime dialing in: {refusal}"
            ))
        }
    }
}

/// `reason` cut to fit a close frame, whose reason holds at most 123 bytes.
fn close_reason(reason: &str) -> String {
    const MAX_BYTES: usize = 123;
    if reason.len() <= MAX_BYTES {
        return reason.to_owned();
    }
    let mut end = MAX_BYTES - '…'.len_utf8();
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &reason[..end])
}

pub(crate) fn authorized(headers: &HeaderMap, expected: &str) -> bool {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let Some(value) = values.next() else {
        return false;
    };
    if values.next().is_some() {
        return false;
    }
    let Ok(value) = value.to_str() else {
        return false;
    };
    let Some(token) = value.strip_prefix("Bearer ") else {
        return false;
    };
    token.len() == expected.len() && bool::from(token.as_bytes().ct_eq(expected.as_bytes()))
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderValue, header};

    use super::authorized;

    /// A test's client ping interval in milliseconds; zero keeps the
    /// daemon's.
    pub(super) static PING_AFTER_MS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    /// A test's pong wait in milliseconds; zero keeps the daemon's.
    pub(super) static PONG_WAIT_MS: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);

    /// A refusal that repeats is logged once, then once a minute with how
    /// many came between (a dial-in runtime was refused 321 times).
    #[test]
    fn a_repeated_refusal_is_logged_once_a_minute_with_its_count() {
        let mut logged = std::collections::HashMap::new();
        let start = std::time::Instant::now();
        let at = |seconds| start + std::time::Duration::from_secs(seconds);
        let line = |logged: &mut _, seconds| {
            super::refusal_log_line(logged, "runtime `box` is already connected", at(seconds))
        };
        assert!(line(&mut logged, 0).is_some());
        assert!(line(&mut logged, 1).is_none());
        assert!(line(&mut logged, 30).is_none());
        let again = line(&mut logged, 61).expect("logged after a minute");
        assert!(again.contains("(2 more "), "{again}");
        assert!(line(&mut logged, 62).is_none());
        assert!(
            super::refusal_log_line(&mut logged, "runtime `other` is already connected", at(62))
                .is_some(),
            "another refusal is its own"
        );
    }

    fn bearer(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(value).expect("authorization header"),
        );
        headers
    }

    #[test]
    fn in_memory_token_is_validated_without_any_file_read() {
        let token = "A".repeat(43);
        assert!(authorized(&bearer(&format!("Bearer {token}")), &token));
        assert!(!authorized(&bearer("Bearer wrong"), &token));
        assert!(!authorized(
            &bearer(&format!("Bearer {}", "A".repeat(42))),
            &token
        ));
        assert!(!authorized(&bearer("Basic abc"), &token));
        assert!(!authorized(&HeaderMap::new(), &token));
    }
}

#[cfg(test)]
mod tls_tests {
    use std::sync::Arc;

    use futures_util::{SinkExt as _, StreamExt as _};
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest as _};

    /// A self-signed certificate for `localhost`, as PEM files in a fresh
    /// directory, and its DER for a client to trust.
    fn certificate() -> (tempfile::TempDir, rustls_pki_types::CertificateDer<'static>) {
        let generated = rcgen::generate_simple_self_signed(vec!["localhost".into()])
            .expect("self-signed certificate");
        let directory = tempfile::tempdir().expect("certificate directory");
        std::fs::write(directory.path().join("cert.pem"), generated.cert.pem()).unwrap();
        std::fs::write(
            directory.path().join("key.pem"),
            generated.signing_key.serialize_pem(),
        )
        .unwrap();
        (directory, generated.cert.der().clone())
    }

    #[test]
    fn a_tls_identity_needs_a_certificate_and_its_key() {
        let (directory, _) = certificate();
        let cert = directory.path().join("cert.pem");
        let key = directory.path().join("key.pem");
        super::load_tls(&cert, &key).expect("TLS identity");
        let missing = directory.path().join("missing.pem");
        let error = super::load_tls(&missing, &key).expect_err("no certificate file");
        assert!(error.to_string().contains("missing.pem"), "{error}");
        let error = super::load_tls(&key, &key).expect_err("a key is no certificate");
        assert!(error.to_string().contains("no certificate"), "{error}");
        let error = super::load_tls(&cert, &cert).expect_err("a certificate is no key");
        assert!(error.to_string().contains("key.pem") || error.to_string().contains("cert.pem"));
    }

    /// A `wss` daemon answers a client that trusts its certificate and
    /// presents the token, and refuses one with a wrong token.
    #[tokio::test]
    async fn the_daemon_serves_websocket_clients_over_tls() {
        let (directory, der) = certificate();
        let tls = super::load_tls(
            &directory.path().join("cert.pem"),
            &directory.path().join("key.pem"),
        )
        .unwrap();
        let fixture = crate::tests::harness();
        let server = Arc::clone(&fixture.server);
        let token = crate::generate_token().unwrap();
        let running = server
            .clone()
            .serve_on(
                std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
                token.clone(),
                Some(tls),
            )
            .await
            .unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(der).unwrap();
        let client = Arc::new(
            rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        let connect = |token: Option<&str>| {
            let client = Arc::clone(&client);
            let url = format!("wss://localhost:{}/ws", running.address().port());
            let token = token.map(str::to_owned);
            async move {
                let mut request = url.into_client_request().unwrap();
                if let Some(token) = token {
                    request
                        .headers_mut()
                        .insert("authorization", format!("Bearer {token}").parse().unwrap());
                }
                tokio_tungstenite::connect_async_tls_with_config(
                    request,
                    None,
                    false,
                    Some(tokio_tungstenite::Connector::Rustls(client)),
                )
                .await
            }
        };
        let error = connect(Some("wrong")).await.expect_err("wrong token");
        assert!(error.to_string().contains("401"), "{error}");
        let (mut socket, _) = connect(Some(token.as_str())).await.expect("wss client");
        socket
            .send(Message::Text(
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "handshake",
                    "params": {
                        "protocol_version": cookie_agent_protocol::CLIENT_PROTOCOL_VERSION,
                        "client": { "kind": "test", "instance_id": uuid_like() },
                    },
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        let reply = socket.next().await.expect("a reply").expect("a frame");
        assert!(reply.to_text().unwrap().contains("\"id\":1"), "{reply}");
        server.shutdown();
        running.wait().await;
        fixture.engine.shutdown().await;
    }

    fn uuid_like() -> &'static str {
        "0192f3a4-5b6c-7d8e-9f00-112233445566"
    }
}

#[cfg(test)]
mod authentication_tests {
    use std::sync::Arc;

    use futures_util::{SinkExt as _, StreamExt as _};
    use serde_json::{Value, json};
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest as _};

    type Socket = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    struct Daemon {
        running: crate::RunningServer,
        token: zeroize::Zeroizing<String>,
        runtime_token: zeroize::Zeroizing<String>,
        fixture: crate::tests::Harness,
    }

    impl Daemon {
        async fn start() -> Self {
            Self::start_on(0).await
        }

        async fn start_on(port: u16) -> Self {
            let fixture = crate::tests::harness();
            let token = crate::generate_token().unwrap();
            let runtime_token = crate::generate_token().unwrap();
            let _ = fixture
                .server
                .shared
                .runtime_token
                .set(runtime_token.clone());
            let running = Arc::clone(&fixture.server)
                .serve_on(
                    std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                    token.clone(),
                    None,
                )
                .await
                .unwrap();
            Self {
                running,
                token,
                runtime_token,
                fixture,
            }
        }

        async fn connect(
            &self,
            path: &str,
            authorization: Option<&str>,
            origin: Option<&str>,
        ) -> Result<Socket, tokio_tungstenite::tungstenite::Error> {
            let url = format!("ws://127.0.0.1:{}{path}", self.running.address().port());
            let mut request = url.into_client_request().unwrap();
            if let Some(token) = authorization {
                request
                    .headers_mut()
                    .insert("authorization", format!("Bearer {token}").parse().unwrap());
            }
            if let Some(origin) = origin {
                request
                    .headers_mut()
                    .insert("origin", origin.parse().unwrap());
            }
            tokio_tungstenite::connect_async(request)
                .await
                .map(|(socket, _)| socket)
        }

        async fn stop(self) {
            self.fixture.server.shutdown();
            self.running.wait().await;
            self.fixture.engine.shutdown().await;
        }
    }

    async fn call(socket: &mut Socket, id: u64, method: &str, params: Value) -> Value {
        socket
            .send(Message::Text(
                json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        loop {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
                .await
                .expect("a reply in time")
                .expect("a frame")
                .expect("a readable frame");
            let Message::Text(text) = frame else {
                continue;
            };
            let value: Value = serde_json::from_str(&text).unwrap();
            if value["id"] == json!(id) {
                return value;
            }
        }
    }

    fn hello(token: Option<&str>) -> Value {
        let mut hello = json!({
            "protocol_version": cookie_agent_protocol::CLIENT_PROTOCOL_VERSION,
            "client": {"kind": "web", "instance_id": "0192f3a4-5b6c-7d8e-9f00-112233445566"},
        });
        if let Some(token) = token {
            hello["token"] = json!(token);
        }
        hello
    }

    /// The socket's next frame is its close, or it ends.
    async fn closes(socket: &mut Socket) -> bool {
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(5), socket.next()).await {
                Err(_) => return false,
                Ok(None | Some(Err(_)) | Some(Ok(Message::Close(_)))) => return true,
                Ok(Some(Ok(_))) => {}
            }
        }
    }

    #[tokio::test]
    async fn the_daemon_pings_a_quiet_client_and_a_pong_keeps_it() {
        super::tests::PING_AFTER_MS.store(100, std::sync::atomic::Ordering::Relaxed);
        let daemon = Daemon::start().await;
        let mut socket = daemon
            .connect("/ws", Some(daemon.token.as_str()), None)
            .await
            .expect("upgrade");
        let reply = call(&mut socket, 1, "handshake", hello(None)).await;
        assert!(reply["result"]["origin"].is_string(), "{reply}");
        // Quiet, the connection is pinged again and again; reading answers
        // each ping with a pong, as a browser does.
        let mut pings = 0;
        while pings < 3 {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
                .await
                .expect("a frame of the quiet connection")
                .expect("an open connection")
                .expect("a readable frame");
            if matches!(frame, Message::Ping(_)) {
                pings += 1;
            }
        }
        // It still answers.
        let reply = call(&mut socket, 2, "session.list", json!({})).await;
        assert!(reply["result"]["sessions"].is_array(), "{reply}");
        daemon.stop().await;
    }

    /// A client that stops answering pings, as one whose connection went
    /// half-open does, is closed once its pong is overdue.
    #[tokio::test]
    async fn the_daemon_closes_a_client_that_does_not_answer_its_ping() {
        super::tests::PING_AFTER_MS.store(100, std::sync::atomic::Ordering::Relaxed);
        super::tests::PONG_WAIT_MS.store(200, std::sync::atomic::Ordering::Relaxed);
        let daemon = Daemon::start().await;
        let mut socket = daemon
            .connect("/ws", Some(daemon.token.as_str()), None)
            .await
            .expect("upgrade");
        let reply = call(&mut socket, 1, "handshake", hello(None)).await;
        assert!(reply["result"]["origin"].is_string(), "{reply}");
        // Not reading sends no pong.
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        assert!(
            closes(&mut socket).await,
            "the daemon closed the connection"
        );
        daemon.stop().await;
    }

    /// The runtime token opens `/runtime` and nothing else; the client token
    /// opens both, and any client may read the runtime token
    /// (`docs/site/specs/runtime-token.md`).
    #[tokio::test]
    async fn the_runtime_token_opens_only_the_runtime_route() {
        let daemon = Daemon::start().await;
        let runtime_token = Some(daemon.runtime_token.as_str());
        for (id, token) in [
            ("devbox", runtime_token),
            ("labbox", Some(daemon.token.as_str())),
        ] {
            let mut socket = daemon
                .connect(&format!("/runtime?id={id}"), token, None)
                .await
                .expect("a runtime dials in");
            let initialize = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
                .await
                .expect("initialize in time")
                .expect("a frame")
                .expect("a readable frame");
            let Message::Text(initialize) = initialize else {
                panic!("initialize is text: {initialize:?}");
            };
            let initialize: Value = serde_json::from_str(&initialize).unwrap();
            assert_eq!(initialize["method"], "runtime/initialize", "{id}");
        }

        // Not on `/ws`: neither in the header nor in the handshake.
        let error = daemon
            .connect("/ws", runtime_token, None)
            .await
            .expect_err("a runtime token on /ws");
        assert!(error.to_string().contains("401"), "{error}");
        let mut socket = daemon.connect("/ws", None, None).await.unwrap();
        let reply = call(&mut socket, 1, "handshake", hello(runtime_token)).await;
        assert_eq!(reply["error"]["code"], -32003, "{reply}");
        assert!(closes(&mut socket).await);

        let mut socket = daemon
            .connect("/ws", Some(daemon.token.as_str()), None)
            .await
            .expect("a client");
        call(&mut socket, 1, "handshake", hello(None)).await;
        let reply = call(&mut socket, 2, "machine.runtime_token", json!({})).await;
        assert_eq!(
            reply["result"]["token"],
            json!(daemon.runtime_token.as_str()),
            "{reply}"
        );
        daemon.stop().await;
    }

    #[tokio::test]
    async fn a_client_authenticates_with_the_header_or_in_its_handshake() {
        let daemon = Daemon::start().await;
        // With the header, the handshake needs no token.
        let mut socket = daemon
            .connect("/ws", Some(daemon.token.as_str()), None)
            .await
            .expect("header-authenticated upgrade");
        let reply = call(&mut socket, 1, "handshake", hello(None)).await;
        assert!(reply["result"]["origin"].is_string(), "{reply}");
        let reply = call(&mut socket, 2, "session.list", json!({})).await;
        assert!(reply["result"]["sessions"].is_array(), "{reply}");

        // Without it, the upgrade succeeds and only `handshake` is answered
        // until the handshake carries the token.
        let mut socket = daemon
            .connect("/ws", None, None)
            .await
            .expect("an upgrade without the header");
        let reply = call(&mut socket, 1, "session.list", json!({})).await;
        assert_eq!(reply["error"]["code"], -32003, "{reply}");
        assert_eq!(reply["error"]["data"]["code"], "unauthenticated");
        let reply = call(
            &mut socket,
            2,
            "handshake",
            hello(Some(daemon.token.as_str())),
        )
        .await;
        assert!(reply["result"]["origin"].is_string(), "{reply}");
        let reply = call(&mut socket, 3, "session.list", json!({})).await;
        assert!(reply["result"]["sessions"].is_array(), "{reply}");

        // A wrong token is answered, then the connection closes.
        let mut socket = daemon.connect("/ws", None, None).await.unwrap();
        let reply = call(&mut socket, 1, "handshake", hello(Some("wrong"))).await;
        assert_eq!(reply["error"]["code"], -32003, "{reply}");
        assert!(closes(&mut socket).await);
        // So does a handshake without one.
        let mut socket = daemon.connect("/ws", None, None).await.unwrap();
        let reply = call(&mut socket, 1, "handshake", hello(None)).await;
        assert_eq!(reply["error"]["code"], -32003, "{reply}");
        assert!(closes(&mut socket).await);

        // A wrong header is refused at the upgrade.
        let error = daemon
            .connect("/ws", Some("wrong"), None)
            .await
            .expect_err("a wrong header");
        assert!(error.to_string().contains("401"), "{error}");
        // Runtimes keep header authentication.
        let error = daemon
            .connect("/runtime?id=devbox", None, None)
            .await
            .expect_err("a runtime without the header");
        assert!(error.to_string().contains("401"), "{error}");
        daemon.stop().await;
    }

    /// `/ws` takes a client from any web origin, which then authenticates
    /// in its handshake like any other; `/runtime` refuses every request
    /// that carries an origin, since a browser is never a runtime.
    #[tokio::test]
    async fn any_web_origin_connects_and_a_runtime_never_carries_one() {
        let daemon = Daemon::start().await;
        for origin in ["https://anything.example", "http://localhost:5173", "null"] {
            let mut socket = daemon
                .connect("/ws", None, Some(origin))
                .await
                .unwrap_or_else(|error| panic!("{origin}: {error}"));
            // The token stays the guard.
            let reply = call(&mut socket, 1, "session.list", json!({})).await;
            assert_eq!(reply["error"]["code"], -32003, "{origin}: {reply}");
            let reply = call(
                &mut socket,
                2,
                "handshake",
                hello(Some(daemon.token.as_str())),
            )
            .await;
            assert!(reply["result"]["origin"].is_string(), "{origin}: {reply}");
            let reply = call(&mut socket, 3, "session.list", json!({})).await;
            assert!(reply["result"]["sessions"].is_array(), "{origin}: {reply}");
        }
        let error = daemon
            .connect(
                "/runtime?id=devbox",
                Some(daemon.token.as_str()),
                Some("http://localhost:5173"),
            )
            .await
            .expect_err("a runtime with an origin");
        assert_eq!(
            refusal(error),
            (
                403,
                "a runtime's request must not carry an Origin header".to_owned()
            )
        );
        daemon.stop().await;
    }

    /// One plain HTTP request to the daemon: its status, headers (names
    /// lowercased), and body.
    async fn http(
        daemon: &Daemon,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
    ) -> (u16, std::collections::BTreeMap<String, String>, Vec<u8>) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let mut stream =
            tokio::net::TcpStream::connect(("127.0.0.1", daemon.running.address().port()))
                .await
                .unwrap();
        let mut request =
            format!("{method} {path} HTTP/1.1\r\nhost: 127.0.0.1\r\nconnection: close\r\n");
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let split = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("a header block");
        let head = String::from_utf8_lossy(&response[..split]).into_owned();
        let mut lines = head.lines();
        let status = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .expect("a status line");
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        (status, headers, response[split + 4..].to_vec())
    }

    /// The built page's service worker and manifest, for installing it:
    /// the worker beside `index.html` under its own name, revalidated on
    /// every load like it, needing no wider scope, and keeping the build's
    /// files for opening the page offline; the manifest with what
    /// Chromium's install criteria ask for.
    async fn the_page_installs_as_an_app(daemon: &Daemon) {
        let (status, headers, body) = http(daemon, "GET", "/sw.js", &[]).await;
        assert_eq!(status, 200);
        assert_eq!(headers["content-type"], "text/javascript; charset=utf-8");
        assert_eq!(headers["cache-control"], "no-cache");
        assert!(!headers.contains_key("service-worker-allowed"));
        assert!(
            headers["content-security-policy"].contains("worker-src 'self';"),
            "{}",
            headers["content-security-policy"]
        );
        let worker = String::from_utf8(body).expect("JavaScript");
        assert!(worker.contains("self.skipWaiting()"), "{worker}");
        assert!(worker.contains("self.clients.claim()"), "{worker}");
        assert!(
            worker.contains("caches.open("),
            "the service worker keeps the page's files"
        );
        let build = worker
            .lines()
            .last()
            .and_then(|line| line.strip_prefix("// build: "))
            .filter(|build| build.len() == 16 && *build != "source")
            .expect("scripts/build-web.sh stamps the build");
        assert!(
            worker.contains(&format!("const BUILD = \"{build}\";")),
            "the build is stamped where the worker names its cache"
        );
        // It keeps the build's hashed files on install.
        let precache = worker
            .lines()
            .find_map(|line| line.strip_prefix("const PRECACHE = "))
            .and_then(|line| line.strip_suffix(';'))
            .expect("a list of files to keep");
        let precache: Vec<String> = serde_json::from_str(precache).expect("a JSON list");
        assert!(
            precache
                .iter()
                .any(|path| cookie_agent_web_assets::get(path).is_some_and(|asset| asset.immutable)),
            "the hashed files are kept"
        );
        for path in &precache {
            assert!(
                cookie_agent_web_assets::get(path).is_some(),
                "{path} is a file of the page"
            );
        }
        // The page carries the same stamp, and the hello names it.
        assert_eq!(cookie_agent_web_assets::build(), Some(build));
        let (_, _, index) = http(daemon, "GET", "/", &[]).await;
        assert!(
            String::from_utf8(index)
                .expect("HTML")
                .contains(&format!("name=\"cookie-web-build\" content=\"{build}\"")),
            "index.html carries the build"
        );
        let mut socket = daemon
            .connect("/ws", Some(daemon.token.as_str()), None)
            .await
            .expect("upgrade");
        let reply = call(&mut socket, 1, "handshake", hello(None)).await;
        assert_eq!(reply["result"]["web_build"], build, "{reply}");
        let (status, headers, body) = http(daemon, "GET", "/manifest.webmanifest", &[]).await;
        assert_eq!(status, 200);
        assert_eq!(headers["content-type"], "application/manifest+json");
        let manifest: serde_json::Value = serde_json::from_slice(&body).expect("a manifest");
        for field in ["name", "short_name", "background_color", "theme_color"] {
            assert!(
                manifest[field]
                    .as_str()
                    .is_some_and(|value| !value.is_empty()),
                "{field}"
            );
        }
        // Relative, so the page installs from any path.
        for field in ["id", "start_url", "scope"] {
            assert_eq!(manifest[field], "./", "{field}");
        }
        assert_eq!(manifest["display"], "standalone");
        assert_ne!(manifest["prefer_related_applications"], true);
        let icons = manifest["icons"].as_array().expect("icons");
        for size in ["192x192", "512x512"] {
            for purpose in ["any", "maskable"] {
                let icon = icons
                    .iter()
                    .find(|icon| icon["sizes"] == size && icon["purpose"] == purpose)
                    .unwrap_or_else(|| panic!("a {size} {purpose} icon"));
                let src = icon["src"].as_str().expect("its path");
                let (status, headers, _) = http(daemon, "GET", &format!("/{src}"), &[]).await;
                assert_eq!(status, 200, "{src}");
                assert_eq!(headers["content-type"], "image/png", "{src}");
            }
        }
        for screenshot in manifest["screenshots"].as_array().into_iter().flatten() {
            let src = screenshot["src"].as_str().expect("its path");
            let (status, headers, _) = http(daemon, "GET", &format!("/{src}"), &[]).await;
            assert_eq!(status, 200, "{src}");
            assert_eq!(headers["content-type"], screenshot["type"], "{src}");
        }
    }

    #[tokio::test]
    async fn the_daemon_serves_the_page_beside_its_endpoints() {
        let daemon = Daemon::start().await;
        let index = cookie_agent_web_assets::get("index.html").expect("an index");
        let (status, headers, body) = http(&daemon, "GET", "/", &[]).await;
        assert_eq!(status, 200);
        assert_eq!(headers["content-type"], "text/html; charset=utf-8");
        assert_eq!(headers["cache-control"], "no-cache");
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(body, index.bytes);
        // Revalidating an unchanged file costs no body.
        let (status, _, body) = http(&daemon, "GET", "/", &[("if-none-match", index.etag)]).await;
        assert_eq!(status, 304);
        assert!(body.is_empty());
        for asset in cookie_agent_web_assets::assets() {
            let (status, headers, body) =
                http(&daemon, "GET", &format!("/{}", asset.path), &[]).await;
            assert_eq!(status, 200, "{}", asset.path);
            assert_eq!(
                headers["content-type"], asset.content_type,
                "{}",
                asset.path
            );
            assert_eq!(
                headers["cache-control"],
                if asset.immutable {
                    "public, max-age=31536000, immutable"
                } else {
                    "no-cache"
                },
                "{}",
                asset.path
            );
            assert_eq!(body, asset.bytes, "{}", asset.path);
            // The viewers of HTML and PDF assets have policies of their own.
            assert_eq!(
                headers["content-security-policy"],
                cookie_agent_web_assets::policy_of(asset.path),
                "{}",
                asset.path
            );
            assert!(!headers.contains_key("content-encoding"), "{}", asset.path);
            // A browser that takes gzip gets the compressed copy, under a
            // tag of its own.
            let Some(gzip) = asset.gzip else {
                continue;
            };
            assert_eq!(headers["vary"], "accept-encoding", "{}", asset.path);
            let (status, headers, body) = http(
                &daemon,
                "GET",
                &format!("/{}", asset.path),
                &[("accept-encoding", "gzip, br")],
            )
            .await;
            assert_eq!(status, 200, "{}", asset.path);
            assert_eq!(headers["content-encoding"], "gzip", "{}", asset.path);
            assert_ne!(headers["etag"], asset.etag, "{}", asset.path);
            assert_eq!(body, gzip, "{}", asset.path);
            let (status, _, _) = http(
                &daemon,
                "GET",
                &format!("/{}", asset.path),
                &[
                    ("accept-encoding", "gzip"),
                    ("if-none-match", &headers["etag"]),
                ],
            )
            .await;
            assert_eq!(status, 304, "{}", asset.path);
        }
        assert!(
            cookie_agent_web_assets::content_security_policy().contains("worker-src 'self';"),
            "the page's service worker is allowed"
        );
        if cookie_agent_web_assets::is_built() {
            the_page_installs_as_an_app(&daemon).await;
        }
        // Any other path, or another method, is not the page.
        for (method, path) in [
            ("GET", "/missing.js"),
            ("GET", "/ws/index.html"),
            ("POST", "/"),
            ("DELETE", "/index.html"),
        ] {
            let (status, _, _) = http(&daemon, method, path, &[]).await;
            assert_eq!(status, 404, "{method} {path}");
        }
        // `/ws` and `/runtime` keep their meaning: a request that is no
        // upgrade is refused there, not answered with the page.
        for path in ["/ws", "/runtime?id=devbox"] {
            let (status, _, body) = http(&daemon, "GET", path, &[]).await;
            assert_ne!(status, 200, "{path}");
            assert_ne!(status, 404, "{path}");
            assert_ne!(body, index.bytes, "{path}");
        }
        daemon.stop().await;
    }

    /// `/ws` accepts `permessage-deflate`, which every browser offers, and
    /// a client that compresses talks to the daemon as any other does.
    #[tokio::test]
    async fn a_client_offering_compression_gets_it() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let daemon = Daemon::start().await;
        let port = daemon.running.address().port();
        // The upgrade answer names the extension.
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        stream
            .write_all(
                format!(
                    "GET /ws HTTP/1.1\r\nhost: 127.0.0.1:{port}\r\nconnection: upgrade\r\n\
                     upgrade: websocket\r\nsec-websocket-version: 13\r\n\
                     sec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
                     sec-websocket-extensions: permessage-deflate; client_max_window_bits\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0; 1];
            stream.read_exact(&mut byte).await.unwrap();
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
        assert!(head.starts_with("http/1.1 101"), "{head}");
        assert!(
            head.lines().any(|line| line
                .strip_prefix("sec-websocket-extensions:")
                .is_some_and(|value| value.trim().starts_with("permessage-deflate"))),
            "{head}"
        );
        drop(stream);
        // A compressing client gets every answer whole.
        let mut socket =
            yawc::WebSocket::connect(format!("ws://127.0.0.1:{port}/ws").parse().unwrap())
                .with_options(yawc::Options::default().with_balanced_compression())
                .await
                .expect("a compressing client connects");
        let mut call = async |id: u64, method: &str, params: Value| -> Value {
            socket
                .send(yawc::Frame::text(
                    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
                        .to_string(),
                ))
                .await
                .unwrap();
            loop {
                let frame =
                    tokio::time::timeout(std::time::Duration::from_secs(5), socket.next_frame())
                        .await
                        .expect("a reply in time")
                        .expect("a frame");
                if frame.opcode() != yawc::OpCode::Text {
                    continue;
                }
                let value: Value = serde_json::from_slice(frame.payload()).unwrap();
                if value["id"] == json!(id) {
                    return value;
                }
            }
        };
        let reply = call(1, "handshake", hello(Some(daemon.token.as_str()))).await;
        assert!(reply["result"]["origin"].is_string(), "{reply}");
        // A request well over the compression threshold, matching no
        // session, answered in full.
        let directory = format!("/{}", "a".repeat(3000));
        let reply = call(2, "session.list", json!({"cwd_identity": directory})).await;
        assert_eq!(reply["result"]["sessions"], json!([]), "{reply}");
        daemon.stop().await;
    }

    #[tokio::test]
    async fn the_page_connects_from_its_own_origin() {
        // The page's origin names the daemon's own port, so pick it first.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let origin = format!("http://127.0.0.1:{port}");
        let daemon = Daemon::start_on(port).await;
        // The page loads without a token, then authenticates in its
        // handshake.
        let (status, _, _) = http(&daemon, "GET", "/", &[("origin", &origin)]).await;
        assert_eq!(status, 200);
        let mut socket = daemon
            .connect("/ws", None, Some(&origin))
            .await
            .expect("the page's own origin");
        let reply = call(
            &mut socket,
            1,
            "handshake",
            hello(Some(daemon.token.as_str())),
        )
        .await;
        assert!(reply["result"]["origin"].is_string(), "{reply}");
        daemon.stop().await;
    }

    /// A close frame's reason holds at most 123 bytes: a longer one is cut
    /// at a character boundary and marked.
    #[test]
    fn a_long_close_reason_is_cut_to_fit() {
        assert_eq!(super::close_reason("short"), "short");
        let fits = "a".repeat(123);
        assert_eq!(super::close_reason(&fits), fits);
        let cut = super::close_reason(&"é".repeat(100));
        assert!(cut.len() <= 123, "{}", cut.len());
        assert!(cut.ends_with('…'), "{cut}");
        assert!(cut.starts_with("éé"), "{cut}");
    }

    /// The status and body of a refused upgrade.
    fn refusal(error: tokio_tungstenite::tungstenite::Error) -> (u16, String) {
        let tokio_tungstenite::tungstenite::Error::Http(response) = error else {
            panic!("an HTTP refusal, not {error}");
        };
        (
            response.status().as_u16(),
            String::from_utf8_lossy(response.body().as_deref().unwrap_or_default()).into_owned(),
        )
    }

    /// A runtime dialing in under an ID the daemon cannot give it is refused
    /// before the upgrade with a status and the reason; one that does not
    /// initialize sees the connection close with code 1011 and the reason,
    /// and the ID is free again.
    #[tokio::test]
    async fn a_refused_dial_in_learns_why() {
        let daemon = Daemon::start().await;
        let token = Some(daemon.token.as_str());
        for (path, status, reason) in [
            (
                "/runtime?id=global",
                403,
                "runtime ID `global` is reserved for the daemon's built-in runtime",
            ),
            (
                "/runtime?id=Dev-Box",
                400,
                "invalid runtime ID `Dev-Box`: it must match [a-z][a-z0-9_]{0,31}",
            ),
        ] {
            let error = daemon
                .connect(path, token, None)
                .await
                .expect_err("refused");
            assert_eq!(refusal(error), (status, reason.to_owned()), "{path}");
        }
        let error = daemon
            .connect("/runtime?id=devbox", Some("wrong"), None)
            .await
            .expect_err("a wrong token");
        assert_eq!(
            refusal(error),
            (401, "the runtime token is missing or wrong".to_owned())
        );

        // A runtime of another major version does not initialize.
        let mut socket = daemon
            .connect("/runtime?id=devbox", token, None)
            .await
            .expect("upgraded");
        let initialize = tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
            .await
            .expect("initialize in time")
            .expect("a frame")
            .expect("a readable frame");
        let Message::Text(initialize) = initialize else {
            panic!("initialize is text: {initialize:?}");
        };
        let initialize: Value = serde_json::from_str(&initialize).unwrap();
        assert_eq!(initialize["method"], "runtime/initialize");
        // Held by the runtime being accepted.
        let error = daemon
            .connect("/runtime?id=devbox", token, None)
            .await
            .expect_err("being accepted");
        assert_eq!(
            refusal(error),
            (409, "runtime `devbox` is already connected".to_owned())
        );
        socket
            .send(Message::Text(
                json!({
                    "jsonrpc": "2.0",
                    "id": initialize["id"],
                    "result": {"protocol_version": "99.0.0", "capabilities": []},
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        let close = loop {
            match tokio::time::timeout(std::time::Duration::from_secs(5), socket.next())
                .await
                .expect("the daemon closes in time")
            {
                Some(Ok(Message::Close(frame))) => break frame.expect("a close frame"),
                Some(Ok(_)) => {}
                other => panic!("a close frame, not {other:?}"),
            }
        };
        assert_eq!(u16::from(close.code), 1011);
        assert!(
            close
                .reason
                .starts_with("runtime `devbox` failed to start: "),
            "{}",
            close.reason
        );
        assert!(close.reason.len() <= 123);
        drop(socket);
        daemon
            .connect("/runtime?id=devbox", token, None)
            .await
            .expect("the ID is free again");
        daemon.stop().await;
    }
}
