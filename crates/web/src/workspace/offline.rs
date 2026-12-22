//! Recent sessions kept in the browser between page loads
//! (`docs/site/specs/offline-web-app.md` section 4): what is written as
//! tail answers and events arrive, what a launch shows before the daemon
//! answers, and what a connection that finds another daemon at the address
//! does. The decisions are `cookie_agent_client_state::offline_cache`'s and
//! the storage is `crate::offline_store`'s; this joins them to the
//! workspace.

use std::time::Duration;

use cookie_agent_client_state::offline_cache::{
    CachedSession, Change, Recorder, SESSION_LIMIT_BYTES, StoreVerdict, merge_inbox, store_verdict,
};
use cookie_agent_protocol::{SessionId, SessionMeta, SessionTree};
use cookie_agent_protocol_transport::ClientDelivery;
use leptos::{prelude::*, task::spawn_local};

use super::Workspace;
use crate::{browser, offline_store};

/// How long what arrives waits to be written: a burst of events is one
/// write.
const WRITE_DELAY: Duration = Duration::from_secs(1);

/// The page's side of the cache for the daemon it connects to.
#[derive(Default)]
pub(super) struct OfflineCache {
    /// The daemon URL the copies are kept under; `None` keeps nothing (a
    /// share guest, a daemon forgotten, or no IndexedDB).
    url: Option<String>,
    recorder: Recorder,
    /// The id the kept copies were written under, once read.
    kept_store_id: Option<String>,
    /// The kept copies are another daemon's and are being deleted: none is
    /// read meanwhile.
    dropped: bool,
    /// The page shows what the cache holds, and no connection has said
    /// whether it still belongs to this daemon.
    shown_cached: bool,
    /// The workspace was shown from the cache, so its first connection
    /// reads on from there as a reconnect does.
    launched_from_cache: bool,
    /// The session list is the daemon's, not the cache's: only then is it
    /// written back.
    list_ready: bool,
    list_dirty: bool,
    flush_scheduled: bool,
    last_open: Option<String>,
}

/// A write the page makes to the database after a change.
enum Write {
    Session {
        session: SessionId,
        root: SessionId,
        json: String,
        last_seq: u64,
        last_event_at: Option<String>,
        viewed: Option<f64>,
    },
    Drop(SessionId),
}

impl Workspace {
    /// Starts keeping the sessions of the daemon at `url`, unless this
    /// page is a share guest's.
    pub(crate) fn enable_cache(self, url: &str) {
        self.offline.update_value(|cache| {
            if cache.url.as_deref() != Some(url) {
                *cache = OfflineCache::default();
                cache.url = Some(url.to_owned());
            }
        });
        // A page that pushes to this daemon tells the service worker, which
        // cannot read what the page keeps in `localStorage`.
        if browser::load(crate::push::PUSH_DAEMON_URL_KEY).as_deref() == Some(url) {
            let url = url.to_owned();
            spawn_local(async move { offline_store::write_push_daemon(Some(&url)).await });
        }
    }

    fn cache_url(self) -> Option<String> {
        self.offline.with_value(|cache| cache.url.clone())
    }

    /// Reads what is kept of the daemon at `url`. A page that has not been
    /// shown yet (`show`) folds the session list and the session about to
    /// open (`pending`, a notification's, else the one open last) into the
    /// store and opens it; the workspace then shows under the reconnecting
    /// pill. Returns whether it did.
    pub(crate) async fn read_cache(self, url: &str, pending: Option<&str>, show: bool) -> bool {
        let Some(record) = offline_store::read_daemon(url).await else {
            return false;
        };
        self.offline.update_value(|cache| {
            if cache.url.as_deref() == Some(url) {
                cache.kept_store_id.clone_from(&record.store_id);
            }
        });
        if !show || self.cache_url().as_deref() != Some(url) {
            return false;
        }
        let Some(list) = record.list.as_deref().and_then(parse_list) else {
            return false;
        };
        let (sessions, trees) = list;
        self.row_trees.set(
            trees
                .into_iter()
                .map(|tree| (tree.session.session_id, tree))
                .collect(),
        );
        self.note_metas(&sessions);
        self.sessions.set(sessions);
        let target = pending
            .or(record.last_open.as_deref())
            .and_then(|id| id.parse::<SessionId>().ok());
        if let Some(session) = target {
            self.seed_session(session).await;
        }
        self.offline.update_value(|cache| {
            cache.shown_cached = true;
            cache.launched_from_cache = true;
        });
        if let Some(session) = target {
            self.open_session(session);
        }
        true
    }

    /// Folds the kept copy of `session_id` into the store as a tail answer,
    /// unless the store holds the session already. Returns whether the
    /// store holds it now.
    pub(super) async fn seed_session(self, session_id: SessionId) -> bool {
        let held = |this: Self| {
            this.store
                .with_value(|store| store.sessions.contains_key(&session_id))
        };
        if held(self) {
            return true;
        }
        let Some((url, dropped)) = self
            .offline
            .with_value(|cache| cache.url.clone().map(|url| (url, cache.dropped)))
        else {
            return false;
        };
        if dropped {
            return false;
        }
        let kept = offline_store::read_session(&url, session_id).await;
        let mut copy = kept.as_deref().and_then(CachedSession::from_json);
        if kept.is_some() && copy.is_none() {
            offline_store::delete_session(&url, session_id).await;
        }
        // What the service worker fetched for a push since the copy was
        // written, which may be the turn the notification announced.
        if let Some(entry) = offline_store::read_inbox(&url, session_id).await {
            if let Some(merged) = merge_inbox(copy.as_ref(), &entry) {
                let json = merged.to_json();
                if json.len() as u64 <= SESSION_LIMIT_BYTES {
                    offline_store::write_session(
                        &url,
                        session_id,
                        self.root_of(session_id),
                        &json,
                        merged.last_seq,
                        merged.last_event_at.map(|at| at.to_string()).as_deref(),
                        Some(browser::now_ms()),
                    )
                    .await;
                    offline_store::enforce_limits(&url).await;
                    copy = Some(merged);
                }
            }
            offline_store::delete_inbox(&url, session_id).await;
        }
        let Some(copy) = copy else {
            return false;
        };
        // The store may have the session by now, or the copies may have
        // been found to be another daemon's.
        if held(self) || self.offline.with_value(|cache| cache.dropped) {
            return held(self);
        }
        self.offline
            .update_value(|cache| cache.recorder.seed(session_id, copy.clone()));
        self.batch(|| {
            for delivery in copy.deliveries(session_id) {
                self.update_store(|store| store.apply_delivery(delivery));
            }
        });
        self.opening.update(|opening| {
            opening.remove(&session_id);
        });
        self.sync_draft();
        true
    }

    /// Whether the workspace was shown from the cache and its first
    /// connection has not adopted it yet.
    pub(super) fn take_launched_from_cache(self) -> bool {
        self.offline
            .try_update_value(|cache| std::mem::take(&mut cache.launched_from_cache))
            .unwrap_or(false)
    }

    /// Notes a delivery for the copies, and schedules their write.
    pub(super) fn cache_observe(self, delivery: &ClientDelivery) {
        let changed = self
            .offline
            .try_update_value(|cache| cache.url.is_some() && cache.recorder.observe(delivery))
            .unwrap_or(false);
        if changed {
            self.schedule_cache_flush();
        }
    }

    /// The session list now is the daemon's: it is kept from here on.
    pub(super) fn cache_list_read(self) {
        self.offline.update_value(|cache| {
            cache.list_ready = true;
            cache.list_dirty = true;
        });
        self.schedule_cache_flush();
    }

    fn schedule_cache_flush(self) {
        let schedule = self
            .offline
            .try_update_value(|cache| {
                let schedule = cache.url.is_some() && !cache.flush_scheduled;
                cache.flush_scheduled |= schedule;
                schedule
            })
            .unwrap_or(false);
        if schedule {
            set_timeout(move || self.flush_cache(), WRITE_DELAY);
        }
    }

    /// Notes that the page views `session` now.
    pub(super) fn cache_touch(self, session: SessionId) {
        if let Some(url) = self.cache_url() {
            spawn_local(async move { offline_store::touch_session(&url, session).await });
        }
    }

    pub(super) fn cache_release(self, session: SessionId) {
        self.offline
            .update_value(|cache| cache.recorder.release(session));
    }

    /// Stops keeping `session`, which was deleted or archived.
    pub(super) fn cache_drop(self, session: SessionId) {
        let Some(url) = self.cache_url() else {
            return;
        };
        self.offline
            .update_value(|cache| cache.recorder.forget(session));
        spawn_local(async move { offline_store::delete_session(&url, session).await });
    }

    /// Writes what changed: each copy that is still of a recent tree, the
    /// session list, and which session was open. Called a second after the
    /// first change, and at once when the page is hidden or leaves.
    pub fn flush_cache(self) {
        let Some(url) = self.cache_url() else {
            return;
        };
        let taken = self.offline.try_update_value(|cache| {
            cache.flush_scheduled = false;
            (
                cache.recorder.take_changes(),
                std::mem::take(&mut cache.list_dirty),
                cache.list_ready,
                cache.last_open.take(),
            )
        });
        let Some((changes, list_dirty, list_ready, last_open)) = taken else {
            return;
        };
        let selected = self.selected.get_untracked();
        let mut writes = Vec::new();
        for change in changes {
            match change {
                Change::Write {
                    session,
                    json,
                    last_seq,
                    last_event_at,
                } if self.is_recent(session) => writes.push(Write::Session {
                    session,
                    root: self.root_of(session),
                    json,
                    last_seq,
                    last_event_at: last_event_at.map(|at| at.to_string()),
                    viewed: (selected == Some(session)).then(browser::now_ms),
                }),
                // A tree that left the recent ones: its copy goes and is
                // not kept until a tail answer makes one again.
                Change::Write { session, .. } => {
                    self.offline
                        .update_value(|cache| cache.recorder.forget(session));
                    writes.push(Write::Drop(session));
                }
                Change::Drop { session } => writes.push(Write::Drop(session)),
            }
        }
        let list = (list_dirty && list_ready)
            .then(|| self.list_json())
            .flatten();
        if writes.is_empty() && list.is_none() && last_open.is_none() {
            return;
        }
        spawn_local(async move {
            let wrote = writes
                .iter()
                .any(|write| matches!(write, Write::Session { .. }));
            for write in writes {
                match write {
                    Write::Session {
                        session,
                        root,
                        json,
                        last_seq,
                        last_event_at,
                        viewed,
                    } => {
                        offline_store::write_session(
                            &url,
                            session,
                            root,
                            &json,
                            last_seq,
                            last_event_at.as_deref(),
                            viewed,
                        )
                        .await;
                    }
                    Write::Drop(session) => offline_store::delete_session(&url, session).await,
                }
            }
            if wrote {
                offline_store::enforce_limits(&url).await;
            }
            if list.is_some() || last_open.is_some() {
                offline_store::write_daemon(
                    &url,
                    offline_store::DaemonPatch {
                        store_id: None,
                        last_open,
                        list,
                    },
                )
                .await;
            }
        });
    }

    /// The session list as the sidebar draws it and the trees of the
    /// recent sessions, as JSON; `None` for a list that is a filter's.
    fn list_json(self) -> Option<String> {
        if self
            .session_filter
            .with_untracked(|filter| *filter != Default::default())
        {
            return None;
        }
        let mut roots = self
            .subscriptions
            .with_value(|subscriptions| subscriptions.recent_roots().collect::<Vec<_>>());
        if let Some(selected) = self.selected.get_untracked() {
            let root = self.root_of(selected);
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        let shown = self.tree.read_untracked();
        let rows = self.row_trees.read_untracked();
        let trees = roots
            .into_iter()
            .filter_map(|root| {
                shown
                    .as_ref()
                    .filter(|tree| tree.session.session_id == root)
                    .or_else(|| rows.get(&root))
            })
            .collect::<Vec<_>>();
        // Write both arrays straight from the signals. A large sidebar
        // otherwise needs both a cloned list and a full JSON value before
        // the browser can save it, even on a tab's way out.
        let mut list = br#"{"sessions":"#.to_vec();
        self.sessions
            .with_untracked(|sessions| serde_json::to_writer(&mut list, sessions))
            .ok()?;
        list.extend_from_slice(br#","trees":"#);
        serde_json::to_writer(&mut list, &trees).ok()?;
        list.push(b'}');
        String::from_utf8(list).ok()
    }

    /// Keeps the list, and which session is open, as they change; and
    /// writes at once when the page is hidden. Called once, at startup.
    pub fn install_offline_cache(self) {
        Effect::new(move |_| {
            self.sessions.track();
            self.row_trees.track();
            self.tree.track();
            let dirty = self.offline.try_update_value(|cache| {
                let dirty = cache.url.is_some() && cache.list_ready;
                cache.list_dirty |= dirty;
                dirty
            });
            if dirty == Some(true) {
                self.schedule_cache_flush();
            }
        });
        Effect::new(move |_| {
            let Some(selected) = self.selected.get() else {
                return;
            };
            let changed = self
                .offline
                .try_update_value(|cache| {
                    let id = selected.to_string();
                    let changed = cache.url.is_some() && cache.last_open.as_deref() != Some(&id);
                    if changed {
                        cache.last_open = Some(id);
                    }
                    changed
                })
                .unwrap_or(false);
            if changed {
                self.schedule_cache_flush();
            }
        });
        browser::on_leaving(move || self.flush_cache());
    }

    /// A connection's hello announced `store_id` (`None` from a daemon that
    /// names none): the copies kept under this URL are deleted when they
    /// were written by another daemon, and a page that showed them reloads.
    pub(crate) fn cache_hello(self, announced: Option<&str>) {
        let Some(url) = self.cache_url() else {
            return;
        };
        let decided = self.offline.try_update_value(|cache| {
            let verdict = store_verdict(cache.kept_store_id.as_deref(), announced);
            let shown = std::mem::take(&mut cache.shown_cached);
            match &verdict {
                StoreVerdict::Keep => {}
                StoreVerdict::Record(id) => cache.kept_store_id = Some(id.clone()),
                StoreVerdict::Drop => {
                    cache.kept_store_id = announced.map(str::to_owned);
                    cache.recorder = Recorder::default();
                    cache.dropped = true;
                    cache.list_ready = false;
                    cache.list_dirty = false;
                    cache.last_open = None;
                }
            }
            (verdict, shown)
        });
        let Some((verdict, shown)) = decided else {
            return;
        };
        let announced = announced.map(str::to_owned);
        match verdict {
            StoreVerdict::Keep => {}
            StoreVerdict::Record(id) => spawn_local(async move {
                offline_store::write_daemon(
                    &url,
                    offline_store::DaemonPatch {
                        store_id: Some(id),
                        ..Default::default()
                    },
                )
                .await;
            }),
            StoreVerdict::Drop => spawn_local(async move {
                offline_store::delete_daemon(&url).await;
                offline_store::write_daemon(
                    &url,
                    offline_store::DaemonPatch {
                        store_id: announced,
                        ..Default::default()
                    },
                )
                .await;
                self.offline.update_value(|cache| cache.dropped = false);
                // What is shown came from the copies just deleted.
                if shown {
                    browser::reload();
                }
            }),
        }
    }

    /// Forget: deletes everything kept of the daemon at `url`, and keeps
    /// nothing more of it.
    pub(crate) fn forget_cache(self, url: &str) {
        self.offline
            .update_value(|cache| *cache = OfflineCache::default());
        let url = url.to_owned();
        spawn_local(async move { offline_store::delete_daemon(&url).await });
    }
}

/// The sessions and trees a kept list holds.
fn parse_list(json: &str) -> Option<(Vec<SessionMeta>, Vec<SessionTree>)> {
    let mut list = serde_json::from_str::<serde_json::Value>(json).ok()?;
    let sessions = serde_json::from_value(list.get_mut("sessions")?.take()).ok()?;
    let trees = serde_json::from_value(list.get_mut("trees")?.take()).unwrap_or_default();
    Some((sessions, trees))
}
