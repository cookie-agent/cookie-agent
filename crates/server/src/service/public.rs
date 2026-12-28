//! The daemon's public listeners and the check that an address reaches it
//! (`docs/site/specs/onboarding-address.md` sections 2 and 3).
//!
//! A public listener is open while the applied `[public] listen` or a check
//! in progress asks for its address: [`Public::sync`] opens and closes them
//! to match, so a configuration saved while a check still runs keeps the
//! port the check opened.

use std::{
    collections::HashSet,
    net::SocketAddr,
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::Duration,
};

use axum::{
    Router,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use cookie_agent_protocol::{
    ADDRESS_CHECK_PATH, AddressCheckOutcome, AddressCheckParams, AddressCheckResult, ConfigStatus,
};
use tokio_util::sync::CancellationToken;

use super::{
    DaemonListener, RunningServer, Server, ServerError, ServerSlot, Shared,
    websocket::{WebSocketState, serve_public},
};

/// How long a check waits for the address to answer.
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// How long before the daemon tries again to open a `[public] listen` it
/// could not.
const REOPEN_AFTER: Duration = Duration::from_secs(10);

/// How long a closing listener's requests hold up the next one's opening.
const CLOSE_WAIT: Duration = Duration::from_secs(1);

/// The public listeners, and the address checks in progress.
#[derive(Default)]
pub(super) struct Public {
    listeners: tokio::sync::Mutex<Listeners>,
    challenges: Mutex<HashSet<String>>,
}

#[derive(Default)]
struct Listeners {
    /// The applied `[public] listen`.
    configured: Option<SocketAddr>,
    /// The `listen` of each check in progress.
    checked: Vec<SocketAddr>,
    open: Vec<Open>,
    /// Why `configured` is not open.
    error: Option<String>,
}

struct Open {
    address: SocketAddr,
    stop: CancellationToken,
    running: RunningServer,
}

impl Listeners {
    fn wants(&self, address: SocketAddr) -> bool {
        self.configured == Some(address) || self.checked.contains(&address)
    }

    /// Closes the listeners nothing asks for any more, then opens
    /// `address` unless it is open.
    async fn sync(
        &mut self,
        shared: &Arc<Shared>,
        server: &ServerSlot,
        address: Option<SocketAddr>,
    ) -> Result<(), ServerError> {
        let (kept, closing) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|open| self.wants(open.address));
        self.open = kept;
        for open in closing {
            open.stop.cancel();
            let _ = tokio::time::timeout(CLOSE_WAIT, open.running.task).await;
        }
        let Some(address) = address else {
            return Ok(());
        };
        if self.open.iter().any(|open| open.address == address) {
            return Ok(());
        }
        let stop = shared.shutdown.child_token();
        let running = serve_public(shared, server, address, stop.clone()).await?;
        self.open.push(Open {
            address,
            stop,
            running,
        });
        Ok(())
    }
}

impl DaemonListener {
    /// Opens the configured `[public] listen` before the daemon is ready.
    pub async fn open_public(&self, address: SocketAddr) -> Result<(), ServerError> {
        let mut listeners = self.shared.public.listeners.lock().await;
        listeners.configured = Some(address);
        listeners
            .sync(&self.shared, &self.server, Some(address))
            .await
    }

    /// Waits for the public listeners to stop after a shutdown.
    pub async fn wait_public(&self) {
        let open = std::mem::take(&mut self.shared.public.listeners.lock().await.open);
        for open in open {
            open.running.wait().await;
        }
    }
}

/// Keeps the public listener at the applied `[public] listen` for as long as
/// `server` serves, trying again while its port cannot be opened.
pub(super) fn follow_configuration(server: &Arc<Server>) {
    let server = Arc::clone(server);
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let mut changes = server.engine.subscribe_runtime_changes();
    // What the listener was opened with, if anything, is this.
    let mut applied = server.public_listen();
    tokio::spawn(async move {
        let mut failed = false;
        loop {
            tokio::select! {
                () = server.shutdown.cancelled() => return,
                changed = changes.recv() => {
                    if matches!(changed, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                        return;
                    }
                }
                () = tokio::time::sleep(REOPEN_AFTER), if failed => {}
            }
            let now = server.public_listen();
            if now != applied || failed {
                applied = now;
                failed = !server.follow_public_listen().await;
            }
        }
    });
}

impl Server {
    fn public_listen(&self) -> Option<SocketAddr> {
        self.engine.configuration().runtime.public.listen
    }

    /// The slot a public listener this server opens serves from.
    fn slot(&self) -> ServerSlot {
        Arc::new(OnceLock::from(Arc::new(self.clone())))
    }

    /// Moves the public listener to the applied `[public] listen`; false
    /// when that cannot be opened.
    pub(super) async fn follow_public_listen(&self) -> bool {
        let mut listeners = self.shared.public.listeners.lock().await;
        let address = self.public_listen();
        listeners.configured = address;
        let opened = if self.shutdown.is_cancelled() {
            Ok(())
        } else {
            listeners.sync(&self.shared, &self.slot(), address).await
        };
        listeners.error = opened.err().map(|error| {
            let reason = match &error {
                ServerError::Listen(error) => error.to_string(),
                error => error.to_string(),
            };
            format!(
                "`[public] listen`: {} cannot be opened: {reason}; share links and webhooks are not served there, and the daemon keeps trying",
                address.map(|address| address.to_string()).unwrap_or_default()
            )
        });
        listeners.error.is_none()
    }

    /// The configuration's status, with why the public listener is not open.
    pub(super) async fn config_status(&self) -> ConfigStatus {
        let mut status = crate::config::status_to_wire(self.engine.configuration_status());
        if let Some(error) = &self.shared.public.listeners.lock().await.error {
            status.diagnostics.insert(0, error.clone());
            status.diagnostics.truncate(256);
        }
        status
    }

    /// `address.check`; the error says what is wrong with `params`.
    pub(super) async fn run_address_check(
        &self,
        params: AddressCheckParams,
    ) -> Result<AddressCheckResult, String> {
        if !cookie_agent_config::valid_page_url(&params.url) {
            return Err("url must be an http:// or https:// URL with no query or fragment".into());
        }
        let listen = params
            .listen
            .map(|listen| {
                listen
                    .parse::<SocketAddr>()
                    .ok()
                    .filter(|address| address.port() != 0)
                    .ok_or("listen must be an IP address and a port other than 0")
            })
            .transpose()?;
        let server = self.clone();
        // A task of its own, so a client that goes away meanwhile does not
        // leave the listener open.
        tokio::spawn(async move { server.check_address_at(&params.url, listen).await })
            .await
            .map_err(|error| error.to_string())
    }

    async fn check_address_at(&self, url: &str, listen: Option<SocketAddr>) -> AddressCheckResult {
        let Some(address) = listen else {
            return self.challenge(url).await;
        };
        let public = &self.shared.public.listeners;
        let opened = {
            let mut listeners = public.lock().await;
            listeners.checked.push(address);
            listeners
                .sync(&self.shared, &self.slot(), Some(address))
                .await
        };
        let result = match opened {
            Ok(()) => self.challenge(url).await,
            Err(_) => AddressCheckResult {
                outcome: AddressCheckOutcome::CannotListen,
                status: None,
            },
        };
        let mut listeners = public.lock().await;
        if let Some(at) = listeners.checked.iter().position(|each| *each == address) {
            listeners.checked.remove(at);
        }
        let _ = listeners.sync(&self.shared, &self.slot(), None).await;
        result
    }

    /// Opens a fresh challenge below `url` and sees who answers.
    async fn challenge(&self, url: &str) -> AddressCheckResult {
        let nothing = AddressCheckResult {
            outcome: AddressCheckOutcome::NoAnswer,
            status: None,
        };
        let mut random = [0_u8; 16];
        if getrandom::getrandom(&mut random).is_err() {
            return nothing;
        }
        let challenge = random
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let challenges = || {
            self.shared
                .public
                .challenges
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        };
        challenges().insert(challenge.clone());
        let answer = ask(url, &challenge).await;
        challenges().remove(&challenge);
        match answer {
            Ok((status, ours)) => AddressCheckResult {
                outcome: if ours {
                    AddressCheckOutcome::Reached
                } else {
                    AddressCheckOutcome::Other
                },
                status: Some(status),
            },
            Err(_) => nothing,
        }
    }
}

/// The status `url` answers `challenge` with, and whether the answer is the
/// challenge.
async fn ask(url: &str, challenge: &str) -> Result<(u16, bool), reqwest::Error> {
    let client = reqwest::Client::builder()
        .timeout(CHECK_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let url = url.trim_end_matches('/');
    let mut answer = client
        .get(format!("{url}/{ADDRESS_CHECK_PATH}/{challenge}"))
        .send()
        .await?;
    let status = answer.status();
    let mut body = Vec::new();
    while status == StatusCode::OK
        && body.len() <= challenge.len()
        && let Ok(Some(piece)) = answer.chunk().await
    {
        body.extend_from_slice(&piece);
    }
    Ok((status.as_u16(), body == challenge.as_bytes()))
}

/// The route both listeners answer a challenge in progress on.
pub(super) fn check_route() -> Router<WebSocketState> {
    Router::new().route(
        &format!("/{ADDRESS_CHECK_PATH}/{{*path}}"),
        get(answer_challenge),
    )
}

async fn answer_challenge(
    State(state): State<WebSocketState>,
    Path(path): Path<String>,
) -> Response {
    let in_progress = state
        .shared
        .public
        .challenges
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&path);
    if in_progress {
        ([(header::CACHE_CONTROL, "no-store")], path).into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

#[cfg(test)]
mod tests;
