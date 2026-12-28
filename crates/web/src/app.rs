//! The page: the connect screen (spec 7.2) under a header with the
//! connection and the theme toggle, and, once connected, the workspace,
//! whose rail carries both instead. Where the browser can install the page
//! as an app, the connect screen and a phone's banner offer it (spec 9).

use crate::modal::popover;
use cookie_agent_client_state::{daemon_status, subscriptions::RedialDelays};
use cookie_agent_protocol::{ClientIdentity, DaemonStatus, ServerHello};
use cookie_agent_protocol_transport::{Client, ClientDelivery, ClientError};
use leptos::{prelude::*, task::spawn_local};

use crate::{
    browser,
    connect::{
        BUILD_RELOAD_KEY, DAEMON_URL_KEY, Launch, THEME_KEY, build_mismatch, connects_by_itself,
        daemon_url_for_page, launch, refused_before_handshake_hint, token_from_input, token_key,
        waits_for_daemon,
    },
    connection,
    icons::{self, Glyph},
    oauth::{self, Lookup},
    push::{self, PUSH_DAEMON_URL_KEY},
    theme::ThemePreference,
    views::{
        AddressDialog, AssetDialogs, FilesOpsView, Install, InstallAction, InstallBanner,
        MediaViewer, RestartBanner, RestartDialog, SessionShareDialogView, ShareDialogView,
        WorkspaceView,
    },
    workspace::Workspace,
};

/// How long a check of the connection after the tab became visible may take
/// before the page redials.
const VISIBLE_CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// How much longer the check waits while a message sent on the connection
/// waits for its answer: a busy daemon is not a dead one, and redialing
/// would leave the answer to a resend.
const VISIBLE_CHECK_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(25);

/// How long a page may stay hidden before it takes its connection for
/// dead when it shows again, and redials at once instead of first asking
/// the daemon ([`VISIBLE_CHECK_TIMEOUT`]): a phone closes a backgrounded
/// page's socket without telling it.
const BACKGROUND_REDIAL_AFTER: std::time::Duration = std::time::Duration::from_secs(30);

/// How often a redial's wait looks whether to end early: the network came
/// back, the tab came back, or the user asked to retry.
const REDIAL_WAKE_CHECK: std::time::Duration = std::time::Duration::from_millis(200);

/// How often the page checks whether the user went idle, which ends what
/// it told the daemon it shows.
const PRESENCE_CHECK: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a connection attempt waits for the daemon's handshake before it
/// counts as unreachable.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Where the page's connection stands.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Phase {
    /// Waiting for a URL and a token.
    Idle,
    Connecting,
    Connected {
        address: String,
        engine_version: String,
        protocol_version: String,
    },
    /// The connection dropped; the page redials with the shared backoff.
    Reconnecting {
        reason: String,
    },
    /// Connecting failed; `hint` says what to change.
    Failed {
        message: String,
        hint: Option<String>,
    },
}

/// The page's connection and its inputs, shared by the components.
#[derive(Clone, Copy)]
pub(crate) struct Connection {
    url: RwSignal<String>,
    token: RwSignal<String>,
    phase: RwSignal<Phase>,
    identity: StoredValue<ClientIdentity>,
    client: StoredValue<Option<Client>>,
    /// Bumped by every connect and forget, so a superseded attempt or
    /// watcher stops.
    generation: StoredValue<u64>,
    /// What the page shows of the daemon; it outlives a redial.
    workspace: Workspace,
    /// The workspace is on screen: it has had a connection, so a redial
    /// keeps it, or it was shown from what the browser kept.
    attached: RwSignal<bool>,
    /// A connection answered since the page last had no workspace: one that
    /// is refused before then ends on the connect screen, and after it a
    /// redial keeps trying.
    connected_once: StoredValue<bool>,
    /// The session a notification asked to open, until a connection that
    /// answered opens it: one that dies unnoticed leaves it for the redial.
    pending_session: StoredValue<Option<String>>,
    /// The asset or attached file a `#…&asset=` or `#…&attachment=` link
    /// asked to show once its session opens.
    pending_asset: StoredValue<Option<push::LinkTarget>>,
    /// The daemon's status (client protocol 1.65.0): how its start goes
    /// while the page waits for it, then what it is busy with.
    daemon: RwSignal<Option<DaemonStatus>>,
    /// This page is a conversation share's guest page.
    pub(crate) is_guest: bool,
    /// The link stopped working, or never did.
    guest_gone: RwSignal<bool>,
    /// A redial should go now rather than wait out its backoff.
    redial_now: StoredValue<bool>,
    /// While reconnecting: when the next redial goes (`Date.now()`), none
    /// while one is dialing; how many redials failed; and whether the
    /// daemon went down to restart.
    redial: RwSignal<Redial>,
}

/// Where a reconnecting page's redials are.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Redial {
    pub(crate) at: Option<f64>,
    pub(crate) attempt: u32,
    pub(crate) for_restart: bool,
}

impl Connection {
    pub(crate) fn engine_version(self) -> String {
        match self.phase.get() {
            Phase::Connected { engine_version, .. } => engine_version,
            _ => String::new(),
        }
    }

    pub(crate) fn offers_workspace_usage(self) -> bool {
        !self.is_guest
            && self
                .daemon
                .with(|status| status.as_ref().is_some_and(|status| status.workspace_usage))
    }

    // Track phase so an open page re-reads after a redial, not on every
    // unrelated daemon-status notification.
    pub(crate) fn workspace_usage_client(self) -> Option<Client> {
        if untrack(|| self.offers_workspace_usage())
            && self
                .phase
                .with(|phase| matches!(phase, Phase::Connected { .. }))
        {
            self.client.get_value()
        } else {
            None
        }
    }

    fn new() -> Self {
        let guest_socket = browser::page_href()
            .as_deref()
            .and_then(crate::guest::socket_url);
        let filled = browser::page_href()
            .as_deref()
            .and_then(daemon_url_for_page)
            .unwrap_or_default();
        let address_fragment = browser::page_fragment().unwrap_or_default();
        let Launch {
            mut url,
            mut token,
            store,
            fragment,
        } = launch(
            &filled,
            browser::load(DAEMON_URL_KEY).as_deref(),
            &address_fragment,
            |url| browser::load(&token_key(url)),
        );
        if let Some(socket) = &guest_socket {
            url.clone_from(socket);
            token.clear();
        }
        // A notification opens the page at `#session=<id>`: its session
        // is on the daemon that pushed it (push notifications spec 9.3).
        let pending_session = push::session_from_fragment(&address_fragment);
        // A figure's link is the page of the daemon that shows it, unlike a
        // notification's, which is on the daemon that pushed it.
        let pending_asset = push::link_target(&address_fragment);
        if pending_session.is_some() && pending_asset.is_none() && store.is_none() {
            let daemon =
                push::notification_daemon(&url, browser::load(PUSH_DAEMON_URL_KEY).as_deref());
            if daemon != url {
                token = browser::load(&token_key(&daemon)).unwrap_or_default();
                url = daemon;
            }
        }
        // A token in the fragment is kept for the daemon and taken out of
        // the address bar, so it never lands in history or a bookmark.
        if let Some(token) = store {
            browser::store(&token_key(&url), &token);
        }
        if let Some(fragment) = fragment {
            browser::replace_fragment(&fragment);
        }
        if pending_session.is_some() {
            browser::replace_fragment(&push::fragment_without_session(
                &browser::page_fragment().unwrap_or_default(),
            ));
        }
        Self {
            url: RwSignal::new(url),
            token: RwSignal::new(token),
            phase: RwSignal::new(Phase::Idle),
            identity: StoredValue::new(connection::tab_identity()),
            client: StoredValue::new(None),
            generation: StoredValue::new(0),
            workspace: Workspace::new(),
            attached: RwSignal::new(false),
            connected_once: StoredValue::new(false),
            pending_session: StoredValue::new(pending_session),
            pending_asset: StoredValue::new(pending_asset),
            daemon: RwSignal::new(None),
            is_guest: guest_socket.is_some(),
            guest_gone: RwSignal::new(false),
            redial_now: StoredValue::new(false),
            redial: RwSignal::new(Redial::default()),
        }
    }

    /// The daemon URL the page connects to.
    pub(crate) fn url(self) -> String {
        self.url.get_untracked().trim().to_owned()
    }

    /// Opens `session` from a clicked notification, on the daemon this
    /// browser's notifications come from: switching to it first when the
    /// page is on another, or leaving it filled in on the connect screen
    /// when the page keeps no token for it.
    ///
    /// On this page's daemon the session shows at once, from what the page
    /// holds of it or loading, and stays pending until a connection that
    /// answered opens it: a phone's page clicked back to the front often
    /// holds a socket that died in the background.
    fn open_notified(self, session: String) {
        let daemon =
            push::notification_daemon(&self.url(), browser::load(PUSH_DAEMON_URL_KEY).as_deref());
        self.pending_session.set_value(Some(session.clone()));
        if daemon == self.url() {
            if self.attached.get_untracked() {
                self.workspace.open_notified_session(&session);
            }
            if self.client.get_value().is_some() {
                self.check();
            }
            return;
        }
        let token = browser::load(&token_key(&daemon)).unwrap_or_default();
        self.url.set(daemon);
        self.token.set(token.clone());
        if connects_by_itself(Some(&self.url()), Some(&token)) {
            self.connect();
        } else {
            self.next_generation();
            self.drop_client();
            self.attached.set(false);
            self.phase.set(Phase::Idle);
        }
    }

    fn next_generation(self) -> u64 {
        self.generation.update_value(|generation| *generation += 1);
        self.generation.get_value()
    }

    fn is_current(self, generation: u64) -> bool {
        self.generation.get_value() == generation
    }

    /// Connects with the URL and token the screen holds.
    fn connect(self) {
        let url = self.url.get_untracked().trim().to_owned();
        let token = token_from_input(&self.token.get_untracked());
        if token != self.token.get_untracked() {
            self.token.set(token.clone());
        }
        if !self.is_guest && !connects_by_itself(Some(&url), Some(&token)) {
            self.phase.set(Phase::Failed {
                message: "Enter the daemon URL and its token.".into(),
                hint: None,
            });
            return;
        }
        self.drop_client();
        let generation = self.next_generation();
        self.phase.set(Phase::Connecting);
        self.daemon.set(None);
        let show_cache = !self.attached.get_untracked();
        if show_cache {
            self.connected_once.set_value(false);
        }
        spawn_local(async move {
            // The browser keeps the session list and the recent sessions of
            // a daemon it connected to: a launch shows them while it
            // connects, and goes on showing them if the daemon does not
            // answer (spec 4.4).
            let mut from_cache = false;
            if !self.is_guest {
                self.workspace.enable_cache(&url);
                let pending = self.pending_session.get_value();
                from_cache = self
                    .workspace
                    .read_cache(&url, pending.as_deref(), show_cache)
                    .await;
                if !self.is_current(generation) {
                    return;
                }
                if from_cache {
                    self.attached.set(true);
                    self.phase.set(Phase::Reconnecting {
                        reason: "connecting to the daemon".into(),
                    });
                }
            }
            let opened = self.open_ready(generation, &url, &token).await;
            if !self.is_current(generation) {
                return;
            }
            match opened {
                Ok((client, hello)) => {
                    self.remember(&url, &token);
                    self.adopt(generation, &url, client, &hello);
                }
                Err(_) if self.is_guest => self.guest_gone.set(true),
                // A daemon that does not answer may be down or the network
                // away: wait for it with the shared backoff, as a dropped
                // connection does. Retry, the network coming back, and the
                // tab showing again redial at once.
                Err(error) if waits_for_daemon(&error) => {
                    self.reconnect(generation, crate::errors::describe(&error), false);
                }
                Err(error) => {
                    if from_cache {
                        self.attached.set(false);
                    }
                    self.phase.set(failure(&error));
                }
            }
        });
    }

    /// Keeps the URL and token of a connection that answered.
    fn remember(self, url: &str, token: &str) {
        if !self.is_guest {
            browser::store(DAEMON_URL_KEY, url);
            browser::store(&token_key(url), token);
        }
    }

    /// Stops waiting for the daemon and shows the connect form, with the
    /// URL and token as they were.
    pub(crate) fn change_daemon(self) {
        self.next_generation();
        self.drop_client();
        self.phase.set(Phase::Idle);
    }

    /// Connects and handshakes, then waits for a daemon that is still
    /// starting to be ready, showing how its start goes meanwhile.
    async fn open_ready(
        self,
        generation: u64,
        url: &str,
        token: &str,
    ) -> Result<(Client, ServerHello), ClientError> {
        // The daemon's clock against the browser's, read across the
        // handshake (docs/site/specs/server-clock.md).
        let sent = browser::now_ms();
        let (client, hello) = {
            use futures_util::future::{Either, select};
            let open = std::pin::pin!(connection::open(url, token, self.identity.get_value()));
            let timeout = gloo_timers::future::sleep(CONNECT_TIMEOUT);
            match select(open, timeout).await {
                Either::Left((opened, _)) => opened?,
                // A daemon that holds the socket and never answers (paused,
                // or behind a dead route) would otherwise leave the page
                // on "Connecting" until the browser gives up.
                Either::Right(_) => {
                    return Err(ClientError::Transport(
                        "the daemon did not answer in time".into(),
                    ));
                }
            }
        };
        crate::clock::set_offset(
            hello
                .server_time
                .map(|server| crate::clock::offset_ms(server, sent, browser::now_ms())),
        );
        let waited = client
            .wait_ready_with(
                &hello,
                |status| {
                    if self.is_current(generation) {
                        self.daemon.set(Some(status.clone()));
                    }
                },
                gloo_timers::future::sleep,
            )
            .await;
        if let Err(error) = waited {
            client.shutdown();
            return Err(error);
        }
        Ok((client, hello))
    }

    /// Makes `client` the page's connection and watches it for a drop.
    fn adopt(self, generation: u64, url: &str, client: Client, hello: &ServerHello) {
        // Only the daemon that serves this page serves plugin pages below
        // it; another daemon's ticket would replace this one's.
        let serves_page = crate::browser::page_origin()
            .is_some_and(|origin| cookie_agent_client_state::plugins::serves_page(url, &origin));
        self.workspace.plugin_pages_here.set(serves_page);
        // The daemon that serves this page also knows its build: a page
        // from a worker's cache that is another build reloads once
        // (docs/site/specs/offline-web-app.md section 3.2).
        if serves_page
            && hello.guest.is_none()
            && let Some(pair) = build_mismatch(
                browser::page_build().as_deref(),
                hello.web_build.as_deref(),
                browser::load_tab(BUILD_RELOAD_KEY).as_deref(),
            )
        {
            browser::store_tab(BUILD_RELOAD_KEY, &pair);
            spawn_local(browser::update_and_reload());
        }
        self.workspace.guest.set(hello.guest.clone());
        if hello.guest.is_none() {
            // Whose sessions the browser kept under this address.
            self.workspace.cache_hello(hello.store_id.as_deref());
        }
        self.connected_once.set_value(true);
        if let Some(ticket) = hello.page_ticket.as_deref().filter(|_| serves_page) {
            crate::browser::set_page_ticket(ticket);
        }
        self.workspace.share_url.set(hello.share_url.clone());
        self.workspace
            .default_permission_mode
            .set(hello.default_permission_mode.unwrap_or_default());
        self.workspace
            .speech
            .set(hello.status.as_ref().and_then(|status| status.speech));
        self.workspace
            .share_page_base
            .set(cookie_agent_client_state::shares::page_base(url).unwrap_or_default());
        // A new connection tries HTTP again for files it shows.
        crate::assets::reset_http();
        // The page waited for the daemon to be ready; what it is busy with
        // comes in its notifications from here on.
        self.daemon.set(
            hello
                .status
                .clone()
                .filter(|status| !daemon_status::is_starting(status)),
        );
        let deliveries = client.subscribe_deliveries();
        self.client.set_value(Some(client.clone()));
        self.workspace.adopt(client);
        if hello.guest.is_none() {
            self.workspace.resubscribe_push(url.to_owned());
        }
        if let Some(session) = self
            .pending_session
            .try_update_value(Option::take)
            .flatten()
        {
            // Shown while the page reconnected, the session is open: the
            // workspace subscribed it again above.
            if !self.workspace.shows_session(&session) {
                self.workspace.open_notified_session(&session);
            }
            match self.pending_asset.try_update_value(Option::take).flatten() {
                Some(push::LinkTarget::Asset(handle)) => {
                    crate::assets::reveal(handle, self.workspace);
                }
                Some(push::LinkTarget::Attachment(sha256)) => {
                    crate::assets::reveal_attachment(sha256, self.workspace);
                }
                // The session panel's Forwards tab, where its row opens it.
                Some(push::LinkTarget::Forward(_)) => {
                    self.workspace
                        .run_command(crate::commands::Command::Forwards);
                }
                Some(push::LinkTarget::Files { place, path, file }) => {
                    self.workspace.open_files(Some(place), path, file);
                }
                None => {}
            }
        } else if let Some(push::LinkTarget::Files { place, path, file }) =
            self.pending_asset.try_update_value(Option::take).flatten()
        {
            // A machine's folder needs no session.
            self.workspace.open_files(Some(place), path, file);
        }
        self.attached.set(true);
        self.phase.set(Phase::Connected {
            address: url.to_owned(),
            engine_version: hello.engine_version.clone(),
            protocol_version: hello.protocol_version.to_string(),
        });
        let Some(mut deliveries) = deliveries else {
            return;
        };
        spawn_local(async move {
            let reason = loop {
                let Some(first) = deliveries.recv().await else {
                    break "the connection closed".to_owned();
                };
                // Everything already delivered applies as one batch: the
                // page hears of the store once, not once a delivery.
                let mut next = Some(first);
                let mut ended = None;
                self.workspace.batch(|| {
                    while let Some(delivery) = next.take() {
                        match delivery {
                            ClientDelivery::Disconnected { error } => {
                                ended = Some(error.to_string());
                                return;
                            }
                            ClientDelivery::DaemonStatus(status) if self.is_current(generation) => {
                                self.workspace.speech.set(status.speech);
                                self.daemon.set(Some(status));
                            }
                            delivery if self.is_current(generation) => {
                                self.workspace.handle(delivery);
                            }
                            _ => {}
                        }
                        next = deliveries.try_recv().ok();
                    }
                });
                if let Some(reason) = ended {
                    break reason;
                }
            };
            if self.is_current(generation) {
                self.reconnect(generation, reason, false);
            }
        });
    }

    /// Redials after a drop with the shared backoff and the tab's identity,
    /// until it connects or the user connects or forgets anew; `at_once`
    /// dials the first time without waiting.
    fn reconnect(self, generation: u64, reason: String, at_once: bool) {
        self.drop_client();
        self.workspace.disconnected();
        self.phase.set(Phase::Reconnecting { reason });
        let url = self.url.get_untracked();
        let token = self.token.get_untracked();
        // A daemon that went down to restart listens again in moments.
        let for_restart = cookie_agent_client_state::subscriptions::restarting(
            self.daemon.get_untracked().as_ref(),
        );
        spawn_local(async move {
            let mut delays = RedialDelays::new(for_restart);
            self.redial_now.set_value(false);
            let mut attempt = 0;
            let mut at_once = at_once;
            loop {
                if !std::mem::take(&mut at_once) {
                    let delay = delays.next_delay();
                    self.redial.set(Redial {
                        at: Some(browser::now_ms() + delay.as_secs_f64() * 1000.0),
                        attempt,
                        for_restart,
                    });
                    self.redial_wait(delay).await;
                    if !self.is_current(generation) {
                        return;
                    }
                }
                attempt += 1;
                self.redial.set(Redial {
                    at: None,
                    attempt,
                    for_restart,
                });
                match self.open_ready(generation, &url, &token).await {
                    Ok((client, hello)) if self.is_current(generation) => {
                        self.remember(&url, &token);
                        self.adopt(generation, &url, client, &hello);
                        return;
                    }
                    Ok((client, _)) => {
                        client.shutdown();
                        return;
                    }
                    Err(error) => {
                        if !self.is_current(generation) {
                            return;
                        }
                        // A browser gives no reason for a socket it could not
                        // open, so the page asks: 404 says the link is revoked
                        // or expired. A daemon that is down says nothing, and
                        // is redialed.
                        if self.is_guest && browser::page_is_gone().await {
                            self.guest_gone.set(true);
                            return;
                        }
                        // A first connection that is refused (a token or
                        // protocol the daemon will not take) ends there:
                        // waiting would not change it.
                        if !self.connected_once.get_value() && !waits_for_daemon(&error) {
                            self.attached.set(false);
                            self.phase.set(failure(&error));
                            return;
                        }
                        self.phase.set(Phase::Reconnecting {
                            reason: crate::errors::describe(&error),
                        });
                    }
                }
            }
        });
    }

    /// Waits `delay` before a redial, or less once something asks to redial
    /// now ([`Self::retry_now`]).
    async fn redial_wait(self, delay: std::time::Duration) {
        let deadline = browser::now_ms() + delay.as_secs_f64() * 1000.0;
        loop {
            if self.redial_now.try_update_value(std::mem::take) != Some(false) {
                return;
            }
            let left = deadline - browser::now_ms();
            if left <= 0.0 {
                return;
            }
            gloo_timers::future::sleep(
                REDIAL_WAKE_CHECK.min(std::time::Duration::from_secs_f64(left / 1000.0)),
            )
            .await;
        }
    }

    /// Ends a reconnecting page's wait before its next redial: the user
    /// asked, or the network or the tab came back.
    pub(crate) fn retry_now(self) {
        if matches!(self.phase.get_untracked(), Phase::Reconnecting { .. }) {
            self.redial_now.set_value(true);
        }
    }

    /// Checks the connection once the tab is visible again, as a phone
    /// suspends background tabs, or the machine woke or its network came
    /// back, and redials when it does not answer. A page that is
    /// reconnecting redials at once.
    fn check(self) {
        let Some(client) = self.client.get_value() else {
            self.retry_now();
            return;
        };
        let generation = self.generation.get_value();
        spawn_local(async move {
            use futures_util::future::{Either, select};
            let answer = std::pin::pin!(client.daemon_status());
            let timeout = gloo_timers::future::sleep(VISIBLE_CHECK_TIMEOUT);
            let answered = match select(answer, timeout).await {
                Either::Left((answer, _)) => answer.is_ok(),
                // A message waits for its answer: give the daemon longer
                // before the connection goes.
                Either::Right((_, answer)) if self.workspace.sending() => {
                    let timeout = gloo_timers::future::sleep(VISIBLE_CHECK_BUSY_TIMEOUT);
                    matches!(select(answer, timeout).await, Either::Left((Ok(_), _)))
                }
                Either::Right(_) => false,
            };
            if !self.is_current(generation) {
                return;
            }
            if answered {
                // What a notification opened went out on a live connection.
                self.pending_session.set_value(None);
            } else {
                let generation = self.next_generation();
                self.reconnect(generation, "the daemon stopped answering".into(), false);
            }
        });
    }

    /// The tab is visible again after `hidden_ms` hidden: a page hidden long
    /// enough redials at once, as a phone has closed its socket by then;
    /// one hidden briefly checks its connection first.
    fn shown(self, hidden_ms: f64) {
        if hidden_ms < BACKGROUND_REDIAL_AFTER.as_secs_f64() * 1000.0
            || self.client.get_value().is_none()
        {
            self.check();
            return;
        }
        let generation = self.next_generation();
        self.reconnect(generation, "the page was in the background".into(), true);
    }

    /// Deletes the stored token and disconnects.
    pub(crate) fn forget(self) {
        self.next_generation();
        // The connection stays open until the daemon dropped this
        // browser's push subscription, so it notifies here no more.
        let client = self.client.get_value();
        self.client.set_value(None);
        let url = self.url();
        spawn_local(async move {
            crate::workspace::release_push(url, client.clone()).await;
            if let Some(client) = client {
                client.shutdown();
            }
        });
        browser::forget(&token_key(self.url.get_untracked().trim()));
        // Its sessions kept in the browser go with its token.
        self.workspace.forget_cache(self.url.get_untracked().trim());
        self.token.set(String::new());
        self.attached.set(false);
        self.phase.set(Phase::Idle);
    }

    fn drop_client(self) {
        if let Some(client) = self.client.get_value() {
            client.shutdown();
        }
        self.client.set_value(None);
    }
}

/// What the connect screen shows for a failed connection.
fn failure(error: &ClientError) -> Phase {
    match error {
        ClientError::ConnectionRefusedBeforeHandshake { .. } => Phase::Failed {
            message: crate::errors::describe(error),
            hint: Some(refused_before_handshake_hint()),
        },
        _ if error.error_code() == Some("unauthenticated") => Phase::Failed {
            message: "The daemon refused the token.".into(),
            hint: Some(
                "Run `cookie web` on the daemon's machine for a link with its token, \
                 or paste the token from its ready line."
                    .into(),
            ),
        },
        _ => Phase::Failed {
            message: crate::errors::describe(error),
            hint: None,
        },
    }
}

/// The page.
#[component]
pub fn App() -> impl IntoView {
    let theme = RwSignal::new(ThemePreference::parse(browser::load(THEME_KEY).as_deref()));
    let system_dark = RwSignal::new(browser::system_prefers_dark());
    browser::on_system_scheme_change(move || system_dark.set(browser::system_prefers_dark()));
    Effect::new(move || {
        let preference = theme.get();
        browser::set_dark(preference.is_dark(system_dark.get()));
        browser::store(THEME_KEY, preference.as_str());
    });

    Install::provide();
    // A sign-in's callback leaves the address bar before anything else
    // reads or rewrites the address.
    let callback = oauth::take_callback();
    let connection = Connection::new();
    // Pasting the daemon link over its connect screen changes only the
    // fragment. Run launch again to consume the token and connect.
    let hash = window_event_listener(
        leptos::ev::Custom::new("hashchange"),
        move |_: web_sys::Event| {
            if !connection.attached.get_untracked()
                && !connection.is_guest
                && browser::page_fragment()
                    .as_deref()
                    .and_then(crate::connect::token_from_fragment)
                    .is_some()
            {
                browser::reload();
            }
        },
    );
    on_cleanup(move || hash.remove());
    let landing = RwSignal::new(None::<Landing>);
    let workspace = connection.workspace;
    // Another tab's transcript choice applies here too.
    browser::on_stored_change(crate::connect::TRANSCRIPT_KEY, move |stored| {
        workspace.show_transcript(crate::connect::transcript_from_storage(stored.as_deref()));
    });
    // The tab that started a sign-in takes the callback another tab of the
    // page landed with.
    oauth::listen(move |state, url| {
        if let Some(server) = oauth::started_here(&state) {
            oauth::post(&oauth::ChannelMessage::Taken {
                state: state.clone(),
            });
            workspace.finish_sign_in(server, url, Some(state));
        }
    });
    if let Some(callback) = callback {
        spawn_local(land(callback, workspace, landing));
    }
    workspace.install_offline_cache();
    browser::on_visible(move |hidden_ms| connection.shown(hidden_ms));
    browser::on_resumed(move || connection.check());
    // Push notifications: a click opens its session, and the daemon hears
    // what the page shows, so it does not push that (spec section 8).
    browser::on_open_session_message(move |session| connection.open_notified(session));
    browser::on_attention_change(move || workspace.report_presence());
    browser::on_user_input(move || workspace.note_input());
    Effect::new(move |_| {
        workspace.selected.track();
        workspace.new_session.track();
        workspace.report_presence();
    });
    spawn_local(async move {
        loop {
            gloo_timers::future::sleep(PRESENCE_CHECK).await;
            workspace.report_presence();
        }
    });
    browser::follow_visual_viewport();
    crate::views::follow_status(workspace);
    if connection.is_guest
        || connects_by_itself(
            Some(&connection.url.get_untracked()),
            Some(&connection.token.get_untracked()),
        )
    {
        connection.connect();
    }

    let connected = Memo::new(move |_| matches!(connection.phase.get(), Phase::Connected { .. }));
    let reconnecting_reason = Memo::new(move |_| match connection.phase.get() {
        Phase::Reconnecting { reason } if connection.attached.get() => Some(reason),
        _ => None,
    });
    let shows_workspace =
        Memo::new(move |_| connected.get() || reconnecting_reason.with(Option::is_some));
    // Waiting for a daemon that never answered yet, and the last reason.
    let waiting = Memo::new(move |_| matches!(connection.phase.get(), Phase::Reconnecting { .. }));
    let waiting_reason = Memo::new(move |_| match connection.phase.get() {
        Phase::Reconnecting { reason } => reason,
        _ => String::new(),
    });
    view! {
        <div class="app-frame flex flex-col overflow-hidden bg-surface text-fg">
            <OAuthLanding landing=landing />
            {move || {
                // Only a change of screen remounts what the page shows: the
                // workspace stays mounted while the page reconnects, so the
                // composer's focus, the scroll positions, and open panels
                // outlive a dropped connection.
                if connection.guest_gone.get() {
                    return view! {
                        <main id="guest-gone" class="flex flex-1 flex-col items-center justify-center gap-2 px-4 text-center">
                            <h1 class="text-xl font-semibold">"This link isn't available"</h1>
                            <p class="text-muted">"It may have expired or been revoked. Ask the person who shared it for a new one."</p>
                        </main>
                    }
                        .into_any();
                }
                if connection.is_guest && !shows_workspace.get() {
                    return view! {
                        <main class="flex flex-1 items-center justify-center px-4 text-muted">"Opening the conversation…"</main>
                    }
                        .into_any();
                }
                if !shows_workspace.get() {
                    return view! {
                        <Header connection=connection theme=theme />
                        <main class="flex flex-1 items-start justify-center overflow-y-auto px-4 py-10">
                            {move || {
                                // A first connection the daemon did not
                                // answer waits for it, instead of ending on
                                // an error. Each redial says why again: the
                                // screen stays, with what was opened on it
                                // (the install steps), and only its reason
                                // changes.
                                if waiting.get() {
                                    view! { <WaitingScreen connection=connection reason=waiting_reason /> }.into_any()
                                } else {
                                    view! { <ConnectScreen connection=connection phase=connection.phase.get() /> }.into_any()
                                }
                            }}
                        </main>
                    }
                        .into_any();
                }
                view! {
                    <Show when=move || reconnecting_reason.get().is_some()>
                        <ReconnectingPill connection=connection reason=reconnecting_reason />
                    </Show>
                    <Show when=move || connected.get()>
                        <DaemonNotice connection=connection />
                        <RestartBanner workspace=connection.workspace />
                        <RestartDialog workspace=connection.workspace />
                        {crate::views::update::dialog(connection.workspace, connection)}
                        <ShareDialogView workspace=connection.workspace />
                        <SessionShareDialogView workspace=connection.workspace />
                        <AddressDialog workspace=connection.workspace />
                        <MediaViewer workspace=connection.workspace />
                        <AssetDialogs workspace=connection.workspace />
                        <FilesOpsView workspace=connection.workspace />
                    </Show>
                    <Show when=move || !connection.is_guest>
                        <InstallBanner />
                    </Show>
                    <WorkspaceView workspace=connection.workspace connection=connection theme=theme />
                }
                    .into_any()
            }}
        </div>
    }
}

/// A dropped connection, floating over the top of the page so nothing
/// under it moves: what happened in plain words, the countdown to the next
/// redial or the attempt dialing now, and Retry now. The raw reason is in
/// its tooltip and read out to a screen reader. A daemon that is starting
/// says how its start goes instead, with its progress bars.
#[component]
fn ReconnectingPill(connection: Connection, reason: Memo<Option<String>>) -> impl IntoView {
    // The countdown moves on while the pill shows.
    let now = RwSignal::new(browser::now_ms());
    let ticker = set_interval_with_handle(
        move || now.set(browser::now_ms()),
        std::time::Duration::from_millis(500),
    )
    .ok();
    on_cleanup(move || {
        if let Some(ticker) = ticker {
            ticker.clear();
        }
    });
    let headline = move || {
        if let Some(status) = connection.daemon.get().filter(daemon_status::is_starting) {
            return daemon_status::starting_text(&status);
        }
        let redial = connection.redial.get();
        match redial.at {
            Some(at) => {
                let seconds = ((at - now.get()) / 1000.0).ceil();
                if seconds >= 1.0 {
                    format!("Lost connection to the daemon. Reconnecting in {seconds:.0} s…")
                } else {
                    "Lost connection to the daemon. Reconnecting…".to_owned()
                }
            }
            None if redial.attempt > 1 => format!("Reconnecting… attempt {}", redial.attempt),
            None => "Reconnecting…".to_owned(),
        }
    };
    let restarting = move || {
        connection
            .redial
            .with(|redial| redial.for_restart && redial.at.is_none())
            && connection
                .daemon
                .with(|status| !status.as_ref().is_some_and(daemon_status::is_starting))
    };
    view! {
        <div class="pointer-events-none fixed inset-x-0 top-14 z-40 flex justify-center px-3">
            <div
                id="reconnecting"
                role="status"
                class="pointer-events-auto flex max-w-full min-w-0 flex-col overflow-hidden rounded-xl bg-raised text-sm shadow-menu ring-1 ring-line"
                title=move || reason.get().map(|reason| format!("Connection lost: {reason}"))
            >
                <div class="flex min-w-0 items-center gap-2 px-3 py-2">
                    <Glyph icon=icondata::LuRefreshCw class="shrink-0 animate-spin text-accent" />
                    <span class="min-w-0 truncate">{headline}</span>
                    <Show when=restarting>
                        <span class="shrink-0 text-muted">"· the daemon may be restarting"</span>
                    </Show>
                    <span class="sr-only">{move || reason.get().map(|reason| format!("({reason})"))}</span>
                    <button
                        type="button"
                        id="retry-now"
                        class="shrink-0 rounded-md px-2 py-0.5 font-medium text-accent hover:bg-hover active:bg-press"
                        on:click=move |_| connection.retry_now()
                    >
                        "Retry now"
                    </button>
                </div>
                <StartingProgress connection=connection />
            </div>
        </div>
    }
}

/// What the daemon is busy with, once connected: a task that does not
/// block it, such as a restart waiting for idle, or the daemon stopping.
#[component]
fn DaemonNotice(connection: Connection) -> impl IntoView {
    let notice = Memo::new(move |_| {
        connection
            .daemon
            .get()
            .as_ref()
            .and_then(daemon_status::notice_text)
    });
    view! {
        <Show when=move || notice.get().is_some()>
            <div id="daemon-status" role="status" class="flex items-center gap-2 border-b border-accent bg-sunken px-3 py-2 text-sm">
                <Glyph icon=icondata::LuCog class="text-accent" />
                <span class="min-w-0 flex-1">{move || notice.get().unwrap_or_default()}</span>
            </div>
            <StartingProgress connection=connection />
        </Show>
    }
}

/// A bar for every task of the daemon that knows how far it is.
#[component]
fn StartingProgress(connection: Connection) -> impl IntoView {
    let bars = move || {
        connection
            .daemon
            .get()
            .map(|status| {
                status
                    .tasks
                    .iter()
                    .filter_map(|task| {
                        daemon_status::task_fraction(task)
                            .map(|fraction| (daemon_status::task_text(task), fraction))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    view! {
        {move || {
            bars()
                .into_iter()
                .map(|(label, fraction)| {
                    view! {
                        <div class="h-1 w-full bg-line-2" role="progressbar" aria-label=label aria-valuemin="0" aria-valuemax="100" aria-valuenow=format!("{:.0}", fraction * 100.0)>
                            <div class="h-1 bg-accent" style=format!("width: {:.1}%", fraction * 100.0)></div>
                        </div>
                    }
                })
                .collect_view()
        }}
    }
}

/// An icon-only button in the header.
const HEADER_BUTTON: &str = "inline-flex min-h-11 min-w-11 items-center justify-center rounded-md text-muted hover:bg-hover hover:text-fg active:bg-press";

/// The connect screen's header; once connected, the rail has these.
#[component]
fn Header(connection: Connection, theme: RwSignal<ThemePreference>) -> impl IntoView {
    view! {
        <header class="flex items-center gap-2 border-b border-line bg-surface-2 px-3">
            <span class="flex min-w-0 flex-1 items-center gap-2 font-mono font-bold whitespace-nowrap">
                <img src="icons/icon.svg" alt="" class="h-6 w-6 shrink-0" />
                "Cookie Agent"
            </span>
            <ConnectionStatus connection=connection compact=false primary=true />
            <ThemeToggle theme=theme class=HEADER_BUTTON />
        </header>
    }
}

/// The theme button: it cycles system, light, and dark.
#[component]
pub(crate) fn ThemeToggle(
    theme: RwSignal<ThemePreference>,
    class: &'static str,
    /// The rail's: its tooltip is the rail's own, beside it.
    #[prop(optional)]
    in_rail: bool,
) -> impl IntoView {
    let tip = move || {
        let preference = theme.get();
        format!(
            "Theme: {} (click for {})",
            preference.name(),
            preference.next().name()
        )
    };
    view! {
        <button
            type="button"
            class=class
            aria-label="Theme"
            data-theme=move || theme.get().name()
            data-tip=move || in_rail.then(tip)
            title=move || (!in_rail).then(tip)
            on:click=move |_| theme.update(|preference| *preference = preference.next())
        >
            <Glyph icon=Signal::derive(move || icons::theme_icon(theme.get())) class="text-lg" />
        </button>
    }
}

/// The connection's state as a small indicator; a click shows the daemon's
/// details, the way to forget it, and the page's credits. `compact` shows
/// only the icon (the rail's); `primary` gives it the ids the page's
/// scripts find it by, for the one instance that is always there.
#[component]
pub(crate) fn ConnectionStatus(
    connection: Connection,
    compact: bool,
    primary: bool,
) -> impl IntoView {
    let open = RwSignal::new(false);
    let confirming = RwSignal::new(false);
    let close = move || {
        open.set(false);
        confirming.set(false);
    };
    let indicator = move || {
        let (icon, label, class) = match connection.phase.get() {
            Phase::Connected { .. } => (
                icondata::LuCircle,
                "connected",
                "text-[0.5rem] [&_svg]:fill-current",
            ),
            Phase::Connecting => (
                icondata::LuLoaderCircle,
                "connecting",
                "animate-spin text-sm",
            ),
            Phase::Reconnecting { .. } => (
                icondata::LuRefreshCw,
                "reconnecting",
                "animate-spin text-sm",
            ),
            Phase::Idle | Phase::Failed { .. } => (icondata::LuUnplug, "offline", "text-sm"),
        };
        view! {
            <Glyph icon=icon class=class />
            <span
                class=if compact { "sr-only" } else { "text-xs" }
                id=(primary && label == "connected").then_some("connected")
            >
                {label}
            </span>
        }
    };
    let tone = move || match connection.phase.get() {
        Phase::Connected { .. } => "text-ok",
        Phase::Connecting | Phase::Reconnecting { .. } => "text-accent",
        Phase::Idle | Phase::Failed { .. } => "text-muted",
    };
    let details = move || match connection.phase.get() {
        Phase::Connected {
            address,
            engine_version,
            protocol_version,
        } => vec![
            ("Daemon", address),
            ("Version", format!("cookie {engine_version}")),
            ("Client protocol", protocol_version),
        ],
        Phase::Connecting => vec![("State", "connecting…".to_owned())],
        Phase::Reconnecting { reason } => vec![("Connection lost", reason)],
        Phase::Idle => vec![("State", "not connected".to_owned())],
        Phase::Failed { message, .. } => vec![("Connecting failed", message)],
    };
    let summary = move || {
        details()
            .into_iter()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    view! {
        <div class="relative">
            <button
                type="button"
                id=primary.then_some("connection")
                aria-label=move || {
                    let state = match connection.phase.get() {
                        Phase::Connected { .. } => "connected",
                        Phase::Connecting => "connecting",
                        Phase::Reconnecting { .. } => "reconnecting",
                        Phase::Idle | Phase::Failed { .. } => "offline",
                    };
                    format!("Connection: {state}")
                }
                class=move || format!("inline-flex min-h-11 min-w-11 items-center justify-center gap-1.5 rounded-full hover:bg-hover active:bg-press {} {}", if compact { "" } else { "px-3" }, tone())
                aria-haspopup="dialog"
                aria-expanded=move || open.get().to_string()
                title=summary
                on:click=move |_| {
                    if open.get_untracked() { close() } else { open.set(true) }
                }
            >
                {indicator}
            </button>
            <Show when=move || open.get()>
                <div class="fixed inset-0 z-30" on:click=move |_| close()></div>
                <div
                    id="connection-details"
                    role="dialog"
                    use:popover
                    aria-label="Connection"
                    class=if compact {
                        "fixed bottom-3 left-3 z-40 flex w-80 max-w-[calc(100vw-1.5rem)] flex-col gap-3 rounded-lg border border-line bg-surface p-3 text-sm shadow-lg sm:left-16"
                    } else {
                        "absolute top-full right-0 z-40 mt-1 flex w-80 max-w-[calc(100vw-1.5rem)] flex-col gap-3 rounded-lg border border-line bg-surface p-3 text-sm shadow-lg"
                    }
                >
                    <div class="flex items-center gap-2">
                        <p class="flex-1 font-bold">"Connection"</p>
                        <button
                            type="button"
                            id="connection-close"
                            class=HEADER_BUTTON
                            aria-label="Close"
                            title="Close"
                            on:click=move |_| close()
                        >
                            <Glyph icon=icondata::LuX />
                        </button>
                    </div>
                    <dl class="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1">
                        {move || {
                            details()
                                .into_iter()
                                .map(|(name, value)| {
                                    view! {
                                        <dt class="text-muted">{name}</dt>
                                        <dd class="min-w-0 font-mono text-xs break-all">{value}</dd>
                                    }
                                })
                                .collect_view()
                        }}
                    </dl>
                    // The daemon can restart from here, as from Settings ›
                    // Configuration: the same confirmation, once the panel
                    // is closed.
                    <Show when=move || {
                        matches!(connection.phase.get(), Phase::Connected { .. })
                            && connection.workspace.can_restart.get()
                    }>
                        <button
                            type="button"
                            id=primary.then_some("connection-restart")
                            data-connection-restart
                            class="inline-flex min-h-11 items-center justify-center gap-2 self-start rounded-lg px-3 text-sm hover:bg-sunken active:bg-press bg-raised shadow-[0_0_0_1px_var(--color-line-2)]"
                            on:click=move |_| {
                                close();
                                connection.workspace.ask_restart();
                            }
                        >
                            <Glyph icon=icondata::LuPower />
                            "Restart daemon"
                        </button>
                    </Show>
                    <Show when=move || connection.attached.get()>
                        <ForgetDaemon connection=connection confirming=confirming primary=primary on_forget=close />
                    </Show>
                </div>
            </Show>
        </div>
    }
}

/// **Forget this daemon**, behind a confirmation: the connection panel's
/// and the Settings view's. `on_forget` runs before the page forgets.
#[component]
pub(crate) fn ForgetDaemon(
    connection: Connection,
    confirming: RwSignal<bool>,
    primary: bool,
    on_forget: impl Fn() + Copy + Send + Sync + 'static,
) -> impl IntoView {
    view! {
        <Show
            when=move || confirming.get()
            fallback=move || {
                view! {
                    <button
                        type="button"
                        id=primary.then_some("forget")
                        data-forget
                        class="inline-flex min-h-11 items-center justify-center gap-2 self-start rounded-lg px-3 text-sm hover:bg-sunken active:bg-press bg-raised shadow-[0_0_0_1px_var(--color-line-2)]"
                        on:click=move |_| confirming.set(true)
                    >
                        <Glyph icon=icondata::LuLogOut />
                        "Forget this daemon"
                    </button>
                }
            }
        >
            <div class="flex flex-col gap-2 rounded-xl p-2 text-sm bg-raised shadow-[0_0_0_1px_var(--color-accent),0_0_0_4px_var(--color-accent-soft)]">
                <p>"Delete this daemon's token from the browser, stop its notifications here, and disconnect? Connecting again takes a new link from `cookie web`."</p>
                <div class="flex flex-wrap gap-2">
                    <button
                        type="button"
                        id=primary.then_some("forget-confirm")
                        data-forget-confirm
                        class="inline-flex min-h-11 items-center justify-center gap-2 rounded-md bg-accent px-3 font-bold text-on-accent hover:bg-accent active:bg-accent-press"
                        on:click=move |_| {
                            on_forget();
                            connection.forget();
                        }
                    >
                        "Forget"
                    </button>
                    <button
                        type="button"
                        class="inline-flex min-h-11 items-center justify-center rounded-lg px-3 hover:bg-sunken active:bg-press bg-raised shadow-[0_0_0_1px_var(--color-line-2)]"
                        on:click=move |_| confirming.set(false)
                    >
                        "Keep it"
                    </button>
                </div>
            </div>
        </Show>
    }
}

/// The licence credit for the page's icons.
/// Where cookie lives, as Settings › About links it.
const LINKS: [(&str, &str); 3] = [
    ("Website", "https://cookie-agent.github.io/"),
    ("Documentation", "https://cookie-agent.github.io/doc/"),
    ("GitHub", "https://github.com/cookie-agent/cookie-agent"),
];

/// What the page is built from and under which licences, as Settings ›
/// About lists it: each with a link to its licence.
const ATTRIBUTIONS: [(&str, &str, &str); 7] = [
    (
        "Icons: Lucide by Lucide Icons and Contributors",
        "ISC",
        "lucide-LICENSE.txt",
    ),
    (
        "Brand logos: Font Awesome Free by Fonticons, Inc.",
        "CC BY 4.0",
        "https://fontawesome.com/license/free",
    ),
    (
        "Brand marks, which belong to their owners: Lobe Icons by LobeHub",
        "MIT",
        "lobe-icons-LICENSE.txt",
    ),
    (
        "Interface font: Inter by The Inter Project Authors",
        "SIL Open Font License 1.1",
        "fonts/Inter-OFL.txt",
    ),
    (
        "Code font: JetBrains Mono by JetBrains s.r.o.",
        "SIL Open Font License 1.1",
        "fonts/JetBrainsMono-OFL.txt",
    ),
    (
        "Code highlighting: highlight.js",
        "BSD 3-Clause",
        "highlight.js-LICENSE.txt",
    ),
    ("Math typesetting: KaTeX", "MIT", "katex-LICENSE.txt"),
];

/// cookie's own license and the third-party notices, which
/// `scripts/build-web.sh` puts beside the page: what, the link's text, and
/// the file.
const LICENSES: [(&str, &str, &str); 2] = [
    ("cookie", "the Cookie Agent License 1.0", "LICENSE.txt"),
    (
        "The software cookie is built from",
        "their own licenses (third-party notices)",
        "THIRD-PARTY-NOTICES.txt",
    ),
];

/// Settings › About: this client's and the daemon's versions and client
/// protocols, the daemon's address, cookie's website, documentation, and
/// repository, and the credits.
pub(crate) fn about_section(connection: Connection) -> impl IntoView {
    let rows = move || {
        let mut rows = vec![
            (
                "Client",
                format!("cookie {} (web)", env!("CARGO_PKG_VERSION")),
            ),
            (
                "Client protocol",
                cookie_agent_protocol::CLIENT_PROTOCOL_VERSION.to_string(),
            ),
        ];
        match connection.phase.get() {
            Phase::Connected {
                address,
                engine_version,
                protocol_version,
            } => {
                rows.push(("Daemon", format!("cookie {engine_version}")));
                rows.push(("Daemon protocol", protocol_version));
                rows.push(("Daemon URL", address));
            }
            _ => rows.push(("Daemon URL", connection.url())),
        }
        rows
    };
    view! {
        {crate::views::update::about(connection.workspace, connection)}
        <h2 class="text-sm font-bold">"Versions"</h2>
        <dl id="about" class="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-sm">
            {move || {
                rows()
                    .into_iter()
                    .map(|(name, value)| view! {
                        <dt class="text-muted">{name}</dt>
                        <dd class="min-w-0 font-mono text-xs break-all" data-about=name>{value}</dd>
                    })
                    .collect_view()
            }}
        </dl>
        <h2 class="mt-4 text-sm font-bold">"Links"</h2>
        <ul id="about-links" class="flex flex-col text-sm">
            {LINKS
                .iter()
                .map(|(name, url)| view! {
                    <li>
                        <a
                            href=*url
                            target="_blank"
                            rel="noopener noreferrer"
                            data-about-link=*name
                            class="inline-flex min-h-11 items-center gap-2 underline decoration-line-2 underline-offset-2 hover:text-accent"
                        >
                            {*name}
                            <span class="font-mono text-xs text-muted no-underline">{*url}</span>
                        </a>
                    </li>
                })
                .collect_view()}
        </ul>
        <h2 class="mt-4 text-sm font-bold">"Licenses"</h2>
        <ul id="licenses" class="flex flex-col text-sm">
            {LICENSES
                .iter()
                .map(|(what, license, file)| view! {
                    <li>
                        {*what}
                        ", under "
                        <a
                            href=*file
                            target="_blank"
                            rel="noopener noreferrer"
                            data-about-license=*file
                            class="inline-flex min-h-11 items-center underline decoration-line-2 underline-offset-2 hover:text-accent"
                        >
                            {*license}
                        </a>
                    </li>
                })
                .collect_view()}
        </ul>
        <h2 class="mt-4 text-sm font-bold">"Credits"</h2>
        <ul id="credits" class="flex flex-col text-sm">
            {ATTRIBUTIONS
                .iter()
                .map(|(what, licence, url)| view! {
                    <li>
                        {*what}
                        ", under the "
                        <a
                            href=*url
                            target="_blank"
                            rel="noopener noreferrer"
                            class="inline-flex min-h-11 items-center underline decoration-line-2 underline-offset-2 hover:text-accent"
                        >
                            {*licence}
                        </a>
                    </li>
                })
                .collect_view()}
        </ul>
    }
}

/// The connect screen while the page waits for a daemon its first
/// connection could not reach (spec 3.3): the daemon's URL, when the next
/// try goes, **Retry now**, and **Change** to the connect form.
#[component]
fn WaitingScreen(connection: Connection, reason: Memo<String>) -> impl IntoView {
    let now = RwSignal::new(browser::now_ms());
    let ticker = set_interval_with_handle(
        move || now.set(browser::now_ms()),
        std::time::Duration::from_millis(500),
    )
    .ok();
    on_cleanup(move || {
        if let Some(ticker) = ticker {
            ticker.clear();
        }
    });
    let status = move || {
        if let Some(status) = connection.daemon.get().filter(daemon_status::is_starting) {
            return daemon_status::starting_text(&status);
        }
        let redial = connection.redial.get();
        match redial.at {
            Some(at) => {
                let seconds = ((at - now.get()) / 1000.0).ceil();
                if seconds >= 1.0 {
                    format!("Trying again in {seconds:.0} s…")
                } else {
                    "Trying again…".to_owned()
                }
            }
            None if redial.attempt > 1 => format!("Trying to connect… attempt {}", redial.attempt),
            None => "Trying to connect…".to_owned(),
        }
    };
    view! {
        <div class="flex w-full max-w-xl flex-col gap-3">
            <div
                id="waiting-for-daemon"
                role="status"
                class="flex flex-col gap-4 rounded-xl p-6 bg-raised shadow-[0_0_0_1px_var(--color-line),0_1px_2px_rgb(0_0_0/0.03)]"
            >
                <div class="flex items-center gap-3">
                    <img src="icons/icon.svg" alt="" class="h-10 w-10 shrink-0" />
                    <div class="min-w-0">
                        <h1 class="text-xl font-bold">"Waiting for the daemon"</h1>
                        <p class="truncate font-mono text-sm text-muted" title=move || connection.url.get()>
                            {move || connection.url.get()}
                        </p>
                    </div>
                </div>
                <p class="flex items-center gap-2 text-sm">
                    <Glyph icon=icondata::LuRefreshCw class="shrink-0 animate-spin text-accent" />
                    <span id="waiting-status">{status}</span>
                </p>
                <p class="text-sm text-muted break-words">
                    "It did not answer: " {move || reason.get()} ". The page connects by itself once it does."
                </p>
                // A first connection that never answered may name the wrong
                // daemon: say what to check, as the connect form did.
                <p class="text-sm text-muted break-words">
                    "Check the daemon URL and that the daemon is running; Change edits them."
                </p>
                <StartingProgress connection=connection />
                <div class="flex flex-wrap gap-3">
                    <button
                        type="button"
                        id="retry-now"
                        class="inline-flex min-h-11 items-center justify-center gap-2 rounded-md bg-accent px-4 font-bold text-on-accent hover:bg-accent active:bg-accent-press"
                        on:click=move |_| connection.retry_now()
                    >
                        <Glyph icon=icondata::LuRefreshCw />
                        "Retry now"
                    </button>
                    <button
                        type="button"
                        id="change-daemon"
                        class="inline-flex min-h-11 items-center justify-center gap-2 rounded-lg px-4 hover:bg-sunken active:bg-press bg-raised shadow-[0_0_0_1px_var(--color-line-2)]"
                        on:click=move |_| connection.change_daemon()
                    >
                        <Glyph icon=icondata::LuPencil />
                        "Change"
                    </button>
                </div>
            </div>
            <footer class="flex flex-col items-center gap-2 px-2 text-center">
                <div class="flex w-full flex-wrap justify-center gap-2 text-left">
                    <InstallAction />
                </div>
            </footer>
        </div>
    }
}

const FIELD: &str = "min-h-11 rounded-lg bg-surface px-3 py-2 font-mono text-fg hover:shadow-[inset_0_0_0_1px_var(--color-faint)] focus:shadow-[inset_0_0_0_1px_var(--color-accent),0_0_0_3px_var(--color-accent-soft)] focus:outline-none shadow-[inset_0_0_0_1px_var(--color-line-2)]";

#[component]
fn ConnectScreen(connection: Connection, phase: Phase) -> impl IntoView {
    // The daemon's status comes after the screen shows, so it is read
    // where it is drawn, not once here.
    let busy = matches!(phase, Phase::Connecting);
    let notice = match phase {
        Phase::Failed { message, hint } => Some((message, hint)),
        _ => None,
    };
    view! {
        <div class="flex w-full max-w-xl flex-col gap-3">
            <form
                class="flex flex-col gap-4 rounded-xl p-6 bg-raised shadow-[0_0_0_1px_var(--color-line),0_1px_2px_rgb(0_0_0/0.03)]"
                on:submit=move |event| {
                    event.prevent_default();
                    connection.connect();
                }
            >
                <div class="flex items-center gap-3">
                    <img src="icons/icon.svg" alt="" class="h-10 w-10 shrink-0" />
                    <div>
                        <h1 class="text-xl font-bold">"Connect to a cookie daemon"</h1>
                        <p class="text-sm text-muted">
                            "Open the link `cookie web` prints, or enter the daemon's URL and token."
                        </p>
                    </div>
                </div>
                <label class="flex flex-col gap-1 text-sm">
                    <span class="font-bold">"Daemon URL"</span>
                    <input
                        type="url"
                        class=FIELD
                        placeholder="wss://host:7419/ws"
                        prop:value=move || connection.url.get()
                        on:input=move |event| {
                            let url = event_target_value(&event);
                            connection
                                .token
                                .set(browser::load(&token_key(url.trim())).unwrap_or_default());
                            connection.url.set(url);
                        }
                    />
                </label>
                <label class="flex flex-col gap-1 text-sm">
                    <span class="font-bold">"Token"</span>
                    <input
                        type="password"
                        autocomplete="off"
                        class=FIELD
                        placeholder="paste the token, or open the link `cookie web` prints"
                        prop:value=move || connection.token.get()
                        on:input=move |event| connection.token.set(event_target_value(&event))
                    />
                </label>
                {move || {
                    connection
                        .daemon
                        .get()
                        .filter(|status| busy && daemon_status::is_starting(status))
                        .map(|status| {
                            view! {
                                <div id="daemon-starting" role="status" class="flex flex-col gap-2 rounded-xl p-3 text-sm bg-raised shadow-[0_0_0_1px_var(--color-accent),0_0_0_4px_var(--color-accent-soft)]">
                                    <p class="flex items-center gap-2">
                                        <Glyph icon=icondata::LuLoaderCircle class="animate-spin text-accent" />
                                        {daemon_status::starting_text(&status)}
                                    </p>
                                    <StartingProgress connection=connection />
                                </div>
                            }
                        })
                }}
                {notice
                    .map(|(message, hint)| {
                        view! {
                            <div role="alert" class="flex gap-2 rounded-xl p-3 text-sm bg-raised shadow-[0_0_0_1px_var(--color-accent),0_0_0_4px_var(--color-accent-soft)]">
                                <Glyph icon=icondata::LuTriangleAlert class="mt-0.5 text-accent" />
                                <div class="min-w-0">
                                    <p>{message}</p>
                                    {hint.map(|hint| view! { <p class="mt-2 font-mono break-words">{hint}</p> })}
                                </div>
                            </div>
                        }
                    })}
                <div class="flex flex-wrap gap-3">
                    <button
                        type="submit"
                        disabled=busy
                        class="inline-flex min-h-11 items-center justify-center gap-2 rounded-md bg-accent px-4 font-bold text-on-accent hover:bg-accent active:bg-accent-press disabled:cursor-not-allowed disabled:opacity-50"
                    >
                        <Glyph
                            icon=if busy { icondata::LuLoaderCircle } else { icondata::LuPlug }
                            class=if busy { "animate-spin" } else { "" }
                        />
                        {if busy { "Connecting…" } else { "Connect" }}
                    </button>
                    <button
                        type="button"
                        class="inline-flex min-h-11 items-center justify-center gap-2 rounded-lg px-4 hover:bg-sunken active:bg-press bg-raised shadow-[0_0_0_1px_var(--color-line-2)]"
                        title="Delete the stored token for this URL"
                        on:click=move |_| connection.forget()
                    >
                        <Glyph icon=icondata::LuLogOut />
                        <span class="sm:hidden">"Forget"</span>
                        <span class="hidden sm:inline">"Forget this daemon"</span>
                    </button>
                </div>
            </form>
            <footer class="flex flex-col items-center gap-2 px-2 text-center">
                <div class="flex w-full flex-wrap justify-center gap-2 text-left">
                    <InstallAction />
                </div>
            </footer>
        </div>
    }
}

/// What a tab the authorization server sent back says about its sign-in,
/// when it does not finish it in the MCP servers.
#[derive(Clone, Debug, PartialEq)]
enum Landing {
    /// Offering the callback to the tab that started the sign-in.
    HandingOver,
    /// That tab took it; this one closes when the browser lets it.
    HandedOver { server: String },
    /// The sign-in waited too long.
    Expired { server: String },
    /// No sign-in this browser started, or one that already ended: the
    /// address, to paste where the sign-in started.
    Unknown { url: String },
}

/// Finishes the sign-in `callback` answers: in the tab that started it when
/// that tab takes it, else here. A callback whose sign-in this browser does
/// not know, or that waited too long, is refused.
async fn land(callback: oauth::Callback, workspace: Workspace, landing: RwSignal<Option<Landing>>) {
    let lookup = callback
        .state
        .as_deref()
        .map_or(Lookup::Unknown, oauth::lookup);
    match lookup {
        Lookup::Unknown => landing.set(Some(Landing::Unknown { url: callback.url })),
        Lookup::Expired(server) => {
            if let Some(state) = &callback.state {
                oauth::forget(state);
            }
            workspace.refresh_sign_ins();
            landing.set(Some(Landing::Expired { server }));
        }
        Lookup::Found(server) => {
            let state = callback.state.unwrap_or_default();
            landing.set(Some(Landing::HandingOver));
            if oauth::hand_off(&state, &callback.url).await {
                landing.set(Some(Landing::HandedOver { server }));
                oauth::close_this_tab();
            } else {
                landing.set(None);
                workspace.finish_sign_in(server, callback.url, Some(state));
            }
        }
    }
}

/// The banner of a tab the authorization server sent back.
#[component]
fn OAuthLanding(landing: RwSignal<Option<Landing>>) -> impl IntoView {
    const BANNER: &str =
        "flex items-start gap-2 border-b border-accent bg-sunken px-3 py-2 text-sm";
    let dismiss = move || {
        view! {
            <button
                type="button"
                id="oauth-landing-close"
                class=format!("{HEADER_BUTTON} -my-2 -mr-2")
                aria-label="Dismiss"
                title="Dismiss"
                on:click=move |_| landing.set(None)
            >
                <Glyph icon=icondata::LuX />
            </button>
        }
    };
    move || {
        landing.get().map(|shown| match shown {
            Landing::HandingOver => view! {
                <div id="oauth-landing" data-landing="handing-over" role="status" class=BANNER>
                    <Glyph icon=icondata::LuRefreshCw class="mt-0.5 shrink-0 animate-spin text-accent" />
                    <span class="min-w-0 flex-1">"Finishing the sign-in…"</span>
                </div>
            }
            .into_any(),
            Landing::HandedOver { server } => view! {
                <div id="oauth-landing" data-landing="handed-over" role="status" class=BANNER>
                    <Glyph icon=icondata::LuCircleCheck class="mt-0.5 shrink-0 text-accent" />
                    <span class="min-w-0 flex-1">
                        {format!("The sign-in to {server} finishes in the tab that started it. You can close this tab.")}
                    </span>
                    {dismiss()}
                </div>
            }
            .into_any(),
            Landing::Expired { server } => view! {
                <div id="oauth-landing" data-landing="expired" role="alert" class=BANNER>
                    <Glyph icon=icondata::LuTriangleAlert class="mt-0.5 shrink-0 text-accent" />
                    <span class="min-w-0 flex-1">
                        {format!("The sign-in to {server} waited too long and was not finished. Start it again from Settings › MCP servers.")}
                    </span>
                    {dismiss()}
                </div>
            }
            .into_any(),
            Landing::Unknown { url } => {
                let copied = url.clone();
                view! {
                    <div id="oauth-landing" data-landing="unknown" role="alert" class=BANNER>
                        <Glyph icon=icondata::LuTriangleAlert class="mt-0.5 shrink-0 text-accent" />
                        <div class="flex min-w-0 flex-1 flex-col gap-2">
                            <span>
                                "This sign-in was not started in this browser, or it has already ended, so it was not finished here. If you started it in the installed app or another browser, copy this address and paste it there, under Settings › MCP servers."
                            </span>
                            <textarea
                                id="oauth-landing-address"
                                readonly
                                rows="2"
                                class="w-full resize-none rounded-lg bg-surface p-2 font-mono text-xs break-all shadow-[inset_0_0_0_1px_var(--color-line-2)]"
                                prop:value=url
                            ></textarea>
                            <button
                                type="button"
                                id="oauth-landing-copy"
                                class="inline-flex min-h-11 items-center justify-center gap-2 self-start rounded-lg px-3 text-sm hover:bg-sunken active:bg-press bg-raised shadow-[0_0_0_1px_var(--color-line-2)]"
                                on:click=move |_| {
                                    let text = copied.clone();
                                    spawn_local(async move {
                                        if !browser::copy_text(&text).await {
                                            browser::select_text("oauth-landing-address");
                                        }
                                    });
                                }
                            >
                                <Glyph icon=icondata::LuCopy />
                                "Copy the address"
                            </button>
                        </div>
                        {dismiss()}
                    </div>
                }
                .into_any()
            }
        })
    }
}
