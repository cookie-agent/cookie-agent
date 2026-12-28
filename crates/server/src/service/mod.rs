mod content_pages;
mod files_pages;
mod forward_pages;
mod guest;
mod page;
mod plugin_pages;
mod public;
pub(crate) mod push_events;
mod routes;
mod runtime_notifications;
mod share_landing;
mod share_pages;
mod transfer_route;
mod webhook_route;
mod websocket;
pub use page::page_url;
pub use websocket::{TlsConfig, load_tls};

use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use cookie_agent_engine::{Engine, status::StatusBoard};
use cookie_agent_protocol::{MessageStream, TransportError, UpdateStatusResult, in_process_pair};
use cookie_agent_protocol_transport::{Authentication, Client};
use thiserror::Error;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

struct UpdateHook {
    status: tokio::sync::watch::Receiver<UpdateStatusResult>,
    install: Box<dyn Fn(String) -> Option<UpdateStatusResult> + Send + Sync>,
}

/// Protocol service composed with one coherent engine runtime.
#[derive(Clone)]
pub struct Server {
    pub(crate) engine: Engine,
    pub(crate) shutdown: CancellationToken,
    /// Set when the daemon shuts down to restart: client connections then
    /// close with code 1012 and the reason `restarting`.
    pub(crate) restarting: Arc<AtomicBool>,
    /// Web Push notifications to the user's browsers.
    pub(crate) push: Arc<crate::push::PushService>,
    /// What the server shares with its listener.
    pub(crate) shared: Arc<Shared>,
    update: Arc<std::sync::OnceLock<UpdateHook>>,
    /// A share connection sees daemon status without owner-only capabilities.
    guest_status: Option<tokio::sync::watch::Receiver<cookie_agent_protocol::DaemonStatus>>,
}

/// A daemon's listener, which serves clients from before the daemon has
/// its [`Server`]: while it starts, clients connect and see its status
/// (`docs/site/specs/daemon-startup.md`), and once [`Self::hand_over`]
/// gives it the server, the same connections are served by it.
#[derive(Clone)]
pub struct DaemonListener {
    pub(crate) shared: Arc<Shared>,
    /// Set once the daemon is ready to serve. The server does not hold it,
    /// so the two do not keep each other alive.
    pub(crate) server: ServerSlot,
}

/// Where a listener finds the server it serves.
pub(crate) type ServerSlot = Arc<std::sync::OnceLock<Arc<Server>>>;

/// What a daemon's listener and its server share.
pub(crate) struct Shared {
    pub(crate) board: StatusBoard,
    transfer_listeners: Mutex<TransferListeners>,
    pub(crate) shutdown: CancellationToken,
    /// Set when the daemon shuts down to restart: client connections then
    /// close with code 1012 and the reason `restarting`.
    pub(crate) restarting: Arc<AtomicBool>,
    /// Every WebSocket client connection holds a receiver of this channel
    /// until it has closed, so a shutdown can wait for each to send its
    /// close frame ([`RunningServer::wait`]).
    pub(crate) connections: Arc<tokio::sync::watch::Sender<()>>,
    /// The daemon's `[server] page_url`, which handshakes report while the
    /// daemon starts; once ready, the server reads its configuration.
    pub(crate) page_url: std::sync::RwLock<Option<String>>,
    /// The page ticket of the token the daemon's listener serves with,
    /// which handshakes report once the daemon is ready.
    pub(crate) page_ticket: std::sync::RwLock<Option<String>>,
    /// The token the daemon's listener serves with, from which the content
    /// route's keys are derived (`content_pages::content_key`).
    pub(crate) token: std::sync::OnceLock<Arc<Zeroizing<String>>>,
    /// The daemon's `[server] runtime_token`, which `/runtime` takes as
    /// well as the client token, and `/ws` never
    /// (`docs/site/specs/runtime-token.md`).
    pub(crate) runtime_token: std::sync::OnceLock<Zeroizing<String>>,
    /// The base of the daemon's share links, `[public] url` or `[server]
    /// page_url`, which handshakes report while the daemon starts.
    pub(crate) share_url: std::sync::RwLock<Option<String>>,
    /// The id the daemon keeps in its data root, which handshakes report
    /// while the daemon starts (`ServerHello::store_id`).
    pub(crate) store_id: std::sync::OnceLock<String>,
    /// The public listeners, and the address checks in progress.
    public: public::Public,
}

impl Shared {
    fn stop(&self) {
        let mut listeners = self.transfer_listeners.lock().expect("listener lock");
        self.shutdown.cancel();
        listeners.lease = None;
    }
}

#[derive(Default)]
struct TransferListeners {
    native: usize,
    lease: Option<cookie_agent_engine::transfer_relay::RelayListener>,
}

impl TransferListeners {
    fn enable(&mut self, server: &ServerSlot) {
        if self.native != 0 && self.lease.is_none() {
            self.lease = server
                .get()
                .map(|server| server.engine.transfer_relay().begin_listening());
        }
    }
}

struct NativeTransferListener(Arc<Shared>);

impl NativeTransferListener {
    fn register(shared: &Arc<Shared>, server: &ServerSlot) -> Self {
        let mut listeners = shared.transfer_listeners.lock().expect("listener lock");
        listeners.native += 1;
        if !shared.shutdown.is_cancelled() {
            listeners.enable(server);
        }
        Self(Arc::clone(shared))
    }
}

impl Drop for NativeTransferListener {
    fn drop(&mut self) {
        let mut listeners = self.0.transfer_listeners.lock().expect("listener lock");
        listeners.native -= 1;
        if listeners.native == 0 {
            listeners.lease = None;
        }
    }
}

impl DaemonListener {
    /// A listener reporting `board`, the status the daemon's engine opens
    /// with.
    #[must_use]
    pub fn new(board: StatusBoard) -> Self {
        Self {
            server: Arc::new(std::sync::OnceLock::new()),
            shared: Arc::new(Shared {
                board,
                transfer_listeners: Mutex::default(),
                shutdown: CancellationToken::new(),
                restarting: Arc::new(AtomicBool::new(false)),
                connections: Arc::new(tokio::sync::watch::Sender::new(())),
                page_url: std::sync::RwLock::new(None),
                page_ticket: std::sync::RwLock::new(None),
                token: std::sync::OnceLock::new(),
                runtime_token: std::sync::OnceLock::new(),
                share_url: std::sync::RwLock::new(None),
                store_id: std::sync::OnceLock::new(),
                public: public::Public::default(),
            }),
        }
    }

    /// Reports `page_url`, the daemon's `[server] page_url`, in the
    /// handshakes of clients that connect while it starts.
    #[must_use]
    pub fn with_page_url(self, page_url: Option<String>) -> Self {
        *self
            .shared
            .page_url
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = page_url;
        self
    }

    /// Lets dial-in runtimes present `runtime_token` on `/runtime`, as
    /// well as the client token.
    #[must_use]
    pub fn with_runtime_token(self, runtime_token: Zeroizing<String>) -> Self {
        let _ = self.shared.runtime_token.set(runtime_token);
        self
    }

    /// Reports `share_url`, the base of the daemon's share links, in the
    /// handshakes of clients that connect while it starts.
    #[must_use]
    pub fn with_share_url(self, share_url: Option<String>) -> Self {
        *self
            .shared
            .share_url
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = share_url;
        self
    }

    /// Reports `store_id`, the id kept in the daemon's data root, in every
    /// handshake, including those of clients that connect while it starts.
    #[must_use]
    pub fn with_store_id(self, store_id: String) -> Self {
        let _ = self.shared.store_id.set(store_id);
        self
    }

    /// The daemon's status.
    #[must_use]
    pub fn board(&self) -> &StatusBoard {
        &self.shared.board
    }

    /// The server for `engine` that this listener hands over to: it shares
    /// the listener's shutdown.
    #[must_use]
    pub fn server(&self, engine: Engine) -> Server {
        Server::with_shared(engine, Arc::clone(&self.shared))
    }

    /// Serves `server` from now on, and says the daemon is ready.
    pub fn hand_over(&self, server: Arc<Server>) {
        {
            // Serialize handover with native listener registration. Either may
            // happen first, but the broker only exists once both are present.
            let mut listeners = self
                .shared
                .transfer_listeners
                .lock()
                .expect("listener lock");
            if self.server.set(Arc::clone(&server)).is_ok() {
                public::follow_configuration(&server);
            }
            if !self.shared.shutdown.is_cancelled() {
                listeners.enable(&self.server);
            }
        }
        self.shared.board.ready();
    }

    /// Says startup failed with `reason`, then waits until every client
    /// connected meanwhile has been told and has closed, for at most
    /// `wait`.
    pub async fn fail(&self, reason: &str, wait: Duration) {
        self.shared.board.fail(
            cookie_agent_protocol::errors::DAEMON_START_FAILED
                .error()
                .detail(reason)
                .build(),
        );
        let _ = tokio::time::timeout(wait, self.shared.connections.closed()).await;
        self.shared.stop();
    }

    /// Stops listening.
    pub fn shutdown(&self) {
        self.shared.stop();
    }
}

impl Server {
    /// A server for `engine`. Within a Tokio runtime it starts sending the
    /// engine's push notifications at once, until [`Self::shutdown`].
    #[must_use]
    pub fn new(engine: Engine) -> Self {
        let board = engine.status_board().clone();
        let listener = DaemonListener::new(board);
        Self::with_shared(engine, listener.shared)
    }

    fn with_shared(engine: Engine, shared: Arc<Shared>) -> Self {
        let push = crate::push::PushService::new(engine.clone());
        push.use_token_of(Arc::clone(&shared));
        if tokio::runtime::Handle::try_current().is_ok() {
            push.start(shared.shutdown.clone());
        }
        Self {
            engine,
            shutdown: shared.shutdown.clone(),
            restarting: Arc::clone(&shared.restarting),
            shared,
            push,
            update: Arc::default(),
            guest_status: None,
        }
    }

    /// Wired by a release daemon before serving, never by embedded servers.
    pub fn set_update_hook(
        &self,
        status: tokio::sync::watch::Receiver<UpdateStatusResult>,
        install: impl Fn(String) -> Option<UpdateStatusResult> + Send + Sync + 'static,
    ) {
        let _ = self.update.set(UpdateHook {
            status,
            install: Box::new(install),
        });
    }

    /// Stops serving: the daemon is `stopping`.
    pub fn shutdown(&self) {
        self.engine.status_board().stopping(false);
        self.shared.stop();
    }

    /// Tells the devices with push notifications that the daemon goes down
    /// to restart, but the one that asked; waits a few seconds at most.
    pub async fn announce_restarting(&self) {
        self.push
            .announce_restarting(std::time::Duration::from_secs(5))
            .await;
    }

    /// Tells the devices with push notifications that the persistent daemon
    /// is up: restarted, or started. Sends in the background.
    pub fn announce_started(&self) {
        let push = Arc::clone(&self.push);
        tokio::spawn(async move {
            push.announce_started(std::time::Duration::from_secs(30))
                .await;
        });
    }

    /// Shuts down to restart: as [`Self::shutdown`], but client connections
    /// close saying the daemon is restarting
    /// ([`cookie_agent_protocol::RESTART_CLOSE_CODE`]).
    pub fn shutdown_for_restart(&self) {
        self.engine.status_board().stopping(true);
        self.restarting.store(true, Ordering::Release);
        self.shared.stop();
    }

    /// Serves one client connection that authenticates as `authentication`
    /// says.
    pub async fn serve_stream<S>(
        self: Arc<Self>,
        stream: S,
        authentication: Authentication,
    ) -> Result<(), TransportError>
    where
        S: MessageStream,
    {
        let connection_shutdown = self.shutdown.child_token();
        cookie_agent_protocol_transport::serve(self, stream, connection_shutdown, authentication)
            .await
    }

    /// Serves one in-process connection on a spawned task and returns the
    /// protocol client attached to it. The session ends with the server's
    /// shutdown or when the client is dropped.
    pub fn connect_in_process(self: Arc<Self>) -> Client {
        let (client, service) = in_process_pair(128);
        tokio::spawn(async move {
            let _ = self
                .serve_stream(service, Authentication::Authenticated)
                .await;
        });
        Client::connect_stream(client)
    }
}

/// How long [`RunningServer::wait`] waits for client connections to close
/// once the listener stopped. Each gets the protocol's shutdown grace (one
/// second) to send what it queued and its close frame; a client slower than
/// this loses its close frame rather than holding up a stop or a restart.
const CONNECTIONS_CLOSE_WAIT: Duration = Duration::from_secs(2);

pub struct RunningServer {
    pub(super) address: SocketAddr,
    pub(super) task: JoinHandle<()>,
    pub(super) connections: Arc<tokio::sync::watch::Sender<()>>,
}

impl RunningServer {
    #[must_use]
    pub const fn address(&self) -> SocketAddr {
        self.address
    }

    /// Waits for the listener to stop after a shutdown, then, for up to
    /// `CONNECTIONS_CLOSE_WAIT`, for every client connection to close:
    /// each has then written its close frame, which says why it closed (the
    /// daemon restarting, say), and the client answered it or its grace ran
    /// out. Without this, a daemon exiting or re-executing right after
    /// would cut connections before their close frames left.
    pub async fn wait(self) {
        let _ = self.task.await;
        let _ = tokio::time::timeout(CONNECTIONS_CLOSE_WAIT, self.connections.closed()).await;
    }
}

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("could not bind websocket listener: {0}")]
    Listen(#[source] io::Error),
    #[error("TLS certificate or key {path}: {reason}")]
    Tls {
        path: std::path::PathBuf,
        reason: String,
    },
}
