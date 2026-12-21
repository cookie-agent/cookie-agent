//! The browser's IndexedDB as the page keeps recent sessions in it
//! (`docs/site/specs/offline-web-app.md` section 4): one database,
//! `cookie-cache`, holding for each daemon URL its session list, and for
//! each cached session its copy and a small index entry. Everything here is
//! storage; what is kept, and when, is decided by
//! `cookie_agent_client_state::offline_cache` and the workspace.
//!
//! IndexedDB is missing in some private windows and fails on a full disk;
//! then nothing is kept and every read finds nothing.
//!
//! Layout (version 1):
//!
//! - `daemons`, keyed by daemon URL: `{ store_id, last_open, list }`.
//! - `sessions`, keyed by `offline_cache::session_key`: `{ copy }`, the
//!   copy's JSON.
//! - `index`, the same keys: `{ session, root, bytes, last_seq,
//!   last_event_at, viewed_at }`, small enough to read in full to pick what
//!   to evict; `last_seq` and `last_event_at` are the cursor the service
//!   worker asks the daemon from when a push arrives.
//! - `inbox`, keyed like `sessions`: what the service worker fetched when a
//!   push arrived, one entry per session, the newest push's replacing the
//!   last: `{ session, daemon, cursor, cursor_timestamp, answer,
//!   fetched_at }`, `answer` being the daemon's JSON text, undecoded. The page
//!   folds it into the session's copy when it opens it
//!   (`offline_cache::merge_inbox`) and deletes it.
//! - `daemons` also holds, under the key `push_daemon`, what the worker
//!   cannot read from `localStorage`: `{ url, base }`, the daemon that
//!   pushes to this browser and the address of its page, where the push
//!   events route is.
//!
//! A new member in a value needs no database version, so the layout is still
//! version 1.

use cookie_agent_client_state::offline_cache::{
    InboxEntry, Kept, daemon_keys, evictions_by_default, replaces, session_key,
};
use cookie_agent_protocol::SessionId;
use js_sys::{Array, Object, Promise, Reflect};
use wasm_bindgen::{JsCast as _, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;
use web_sys::{IdbDatabase, IdbKeyRange, IdbRequest, IdbTransaction, IdbTransactionMode};

const DATABASE: &str = "cookie-cache";
const VERSION: u32 = 1;
const DAEMONS: &str = "daemons";
const SESSIONS: &str = "sessions";
const INDEX: &str = "index";
const INBOX: &str = "inbox";
/// The key in `daemons` of the daemon that pushes to this browser; no daemon
/// URL looks like it.
const PUSH_DAEMON: &str = "push_daemon";

type Stored<T> = Result<T, JsValue>;

/// What is kept of a daemon besides its sessions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DaemonRecord {
    /// The id the copies were kept under (`ServerHello.store_id`).
    pub store_id: Option<String>,
    /// The session open when the page last closed.
    pub last_open: Option<String>,
    /// The session list and the trees of the cached sessions, as JSON.
    pub list: Option<String>,
}

/// Members of a [`DaemonRecord`] to change; the others stay.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DaemonPatch {
    pub store_id: Option<String>,
    pub last_open: Option<String>,
    pub list: Option<String>,
}

fn resolve_on(request: &IdbRequest) -> Promise {
    Promise::new(&mut |resolve, reject| {
        let read = request.clone();
        // Only one event fires. A separate once_into_js callback for the
        // other outcome would never release its captured values.
        let settle = Closure::once_into_js(move |event: web_sys::Event| {
            if event.type_() == "success" {
                let _ = resolve.call1(&JsValue::NULL, &read.result().unwrap_or(JsValue::UNDEFINED));
            } else {
                let _ = reject.call1(&JsValue::NULL, &JsValue::from_str("IndexedDB failed"));
            }
        });
        request.set_onsuccess(Some(settle.unchecked_ref()));
        request.set_onerror(Some(settle.unchecked_ref()));
    })
}

async fn result_of(request: Stored<IdbRequest>) -> Stored<JsValue> {
    JsFuture::from(resolve_on(&request?)).await
}

/// Resolves when the transaction commits.
fn committed(transaction: &IdbTransaction) -> Promise {
    Promise::new(&mut |resolve, reject| {
        // An error is followed by an abort: only the abort settles it.
        let settle = Closure::once_into_js(move |event: web_sys::Event| {
            if event.type_() == "complete" {
                let _ = resolve.call0(&JsValue::NULL);
            } else {
                let _ = reject.call1(&JsValue::NULL, &JsValue::from_str("IndexedDB aborted"));
            }
        });
        transaction.set_oncomplete(Some(settle.unchecked_ref()));
        transaction.set_onabort(Some(settle.unchecked_ref()));
    })
}

thread_local! {
    /// The database once opened.
    static OPENED: std::cell::RefCell<Option<IdbDatabase>> = const { std::cell::RefCell::new(None) };
}

async fn open() -> Stored<IdbDatabase> {
    if let Some(database) = OPENED.with(|opened| opened.borrow().clone()) {
        return Ok(database);
    }
    let database = connect().await?;
    // Another tab upgrading the database needs this one out of its way.
    let leave = {
        let database = database.clone();
        Closure::once_into_js(move |_: web_sys::Event| {
            database.close();
            OPENED.with(|opened| *opened.borrow_mut() = None);
        })
    };
    database.set_onversionchange(Some(leave.unchecked_ref()));
    OPENED.with(|opened| *opened.borrow_mut() = Some(database.clone()));
    Ok(database)
}

async fn connect() -> Stored<IdbDatabase> {
    let factory = web_sys::window()
        .ok_or_else(|| JsValue::from_str("no window"))?
        .indexed_db()?
        .ok_or_else(|| JsValue::from_str("no IndexedDB"))?;
    let request = factory.open_with_u32(DATABASE, VERSION)?;
    let upgrade = {
        let request = request.clone();
        Closure::once_into_js(move |_: web_sys::Event| {
            if let Ok(database) = request.result().and_then(|db| db.dyn_into::<IdbDatabase>()) {
                for store in [DAEMONS, SESSIONS, INDEX, INBOX] {
                    let _ = database.create_object_store(store);
                }
            }
        })
    };
    request.set_onupgradeneeded(Some(upgrade.unchecked_ref()));
    JsFuture::from(resolve_on(&request)).await?.dyn_into()
}

fn stores(names: &[&str]) -> Array {
    names.iter().map(|name| JsValue::from_str(name)).collect()
}

async fn transaction(names: &[&str], write: bool) -> Stored<IdbTransaction> {
    let mode = if write {
        IdbTransactionMode::Readwrite
    } else {
        IdbTransactionMode::Readonly
    };
    open()
        .await?
        .transaction_with_str_sequence_and_mode(&stores(names), mode)
}

fn text(object: &JsValue, member: &str) -> Option<String> {
    Reflect::get(object, &JsValue::from_str(member))
        .ok()
        .and_then(|value| value.as_string())
}

fn number(object: &JsValue, member: &str) -> Option<f64> {
    Reflect::get(object, &JsValue::from_str(member))
        .ok()
        .and_then(|value| value.as_f64())
}

fn object(members: &[(&str, JsValue)]) -> Object {
    let object = Object::new();
    for (name, value) in members {
        let _ = Reflect::set(&object, &JsValue::from_str(name), value);
    }
    object
}

fn string_or_null(value: Option<&str>) -> JsValue {
    value.map_or(JsValue::NULL, JsValue::from_str)
}

fn range(url: &str) -> Stored<JsValue> {
    let (from, to) = daemon_keys(url);
    IdbKeyRange::bound(&JsValue::from_str(&from), &JsValue::from_str(&to)).map(JsValue::from)
}

/// What is kept of the daemon at `url`.
pub async fn read_daemon(url: &str) -> Option<DaemonRecord> {
    let read = async {
        let transaction = transaction(&[DAEMONS], false).await?;
        let record = result_of(
            transaction
                .object_store(DAEMONS)?
                .get(&JsValue::from_str(url)),
        )
        .await?;
        Ok::<_, JsValue>(record)
    }
    .await
    .ok()?;
    if read.is_undefined() || read.is_null() {
        return None;
    }
    Some(DaemonRecord {
        store_id: text(&read, "store_id"),
        last_open: text(&read, "last_open"),
        list: text(&read, "list"),
    })
}

/// Changes the members of the daemon's record `patch` names.
pub async fn write_daemon(url: &str, patch: DaemonPatch) {
    let _ = async {
        let transaction = transaction(&[DAEMONS], true).await?;
        let store = transaction.object_store(DAEMONS)?;
        let key = JsValue::from_str(url);
        let held = result_of(store.get(&key)).await?;
        let pick = |new: Option<String>, member: &str| {
            new.or_else(|| {
                (!held.is_undefined() && !held.is_null())
                    .then(|| text(&held, member))
                    .flatten()
            })
        };
        let record = object(&[
            (
                "store_id",
                string_or_null(pick(patch.store_id, "store_id").as_deref()),
            ),
            (
                "last_open",
                string_or_null(pick(patch.last_open, "last_open").as_deref()),
            ),
            ("list", string_or_null(pick(patch.list, "list").as_deref())),
        ]);
        store.put_with_key(&record, &key)?;
        JsFuture::from(committed(&transaction)).await?;
        Ok::<_, JsValue>(())
    }
    .await;
}

/// The JSON of a session's copy.
pub async fn read_session(url: &str, session: SessionId) -> Option<String> {
    let record = async {
        let transaction = transaction(&[SESSIONS], false).await?;
        result_of(
            transaction
                .object_store(SESSIONS)?
                .get(&JsValue::from_str(&session_key(url, session))),
        )
        .await
    }
    .await
    .ok()?;
    text(&record, "copy")
}

/// Keeps a session's copy, unless one that reaches further is kept already
/// (another tab wrote it). `viewed` is when the page viewed the session; a
/// copy that has none keeps the time it was first written.
pub async fn write_session(
    url: &str,
    session: SessionId,
    root: SessionId,
    json: &str,
    last_seq: u64,
    last_event_at: Option<&str>,
    viewed: Option<f64>,
) {
    let _ = async {
        let transaction = transaction(&[SESSIONS, INDEX], true).await?;
        let sessions = transaction.object_store(SESSIONS)?;
        let index = transaction.object_store(INDEX)?;
        let key = JsValue::from_str(&session_key(url, session));
        let held = result_of(index.get(&key)).await?;
        let known = !held.is_undefined() && !held.is_null();
        if known && !replaces(number(&held, "last_seq").map(|seq| seq as u64), last_seq) {
            return Ok(());
        }
        let viewed_at = viewed
            .or_else(|| known.then(|| number(&held, "viewed_at")).flatten())
            .unwrap_or_else(crate::browser::now_ms);
        sessions.put_with_key(&object(&[("copy", JsValue::from_str(json))]), &key)?;
        index.put_with_key(
            &object(&[
                ("session", JsValue::from_str(&session.to_string())),
                ("root", JsValue::from_str(&root.to_string())),
                ("bytes", JsValue::from_f64(json.len() as f64)),
                ("last_seq", JsValue::from_f64(last_seq as f64)),
                ("last_event_at", string_or_null(last_event_at)),
                ("viewed_at", JsValue::from_f64(viewed_at)),
            ]),
            &key,
        )?;
        JsFuture::from(committed(&transaction)).await?;
        Ok::<_, JsValue>(())
    }
    .await;
}

/// Notes that the page views a session now.
pub async fn touch_session(url: &str, session: SessionId) {
    let _ = async {
        let transaction = transaction(&[INDEX], true).await?;
        let index = transaction.object_store(INDEX)?;
        let key = JsValue::from_str(&session_key(url, session));
        let held = result_of(index.get(&key)).await?;
        if held.is_undefined() || held.is_null() {
            return Ok(());
        }
        let _ = Reflect::set(
            &held,
            &JsValue::from_str("viewed_at"),
            &JsValue::from_f64(crate::browser::now_ms()),
        );
        index.put_with_key(&held, &key)?;
        JsFuture::from(committed(&transaction)).await?;
        Ok::<_, JsValue>(())
    }
    .await;
}

/// Deletes a session's copy.
pub async fn delete_session(url: &str, session: SessionId) {
    let _ = async {
        let transaction = transaction(&[SESSIONS, INDEX, INBOX], true).await?;
        let key = JsValue::from_str(&session_key(url, session));
        transaction.object_store(SESSIONS)?.delete(&key)?;
        transaction.object_store(INDEX)?.delete(&key)?;
        transaction.object_store(INBOX)?.delete(&key)?;
        JsFuture::from(committed(&transaction)).await?;
        Ok::<_, JsValue>(())
    }
    .await;
}

/// Deletes everything kept of the daemon at `url`: Forget, and a daemon
/// whose id changed.
pub async fn delete_daemon(url: &str) {
    let _ = async {
        let transaction = transaction(&[DAEMONS, SESSIONS, INDEX, INBOX], true).await?;
        transaction
            .object_store(DAEMONS)?
            .delete(&JsValue::from_str(url))?;
        transaction.object_store(SESSIONS)?.delete(&range(url)?)?;
        transaction.object_store(INDEX)?.delete(&range(url)?)?;
        transaction.object_store(INBOX)?.delete(&range(url)?)?;
        JsFuture::from(committed(&transaction)).await?;
        Ok::<_, JsValue>(())
    }
    .await;
}

/// Deletes the copies of the daemon at `url` that its limits do not
/// leave room for (`offline_cache::evictions`).
pub async fn enforce_limits(url: &str) {
    let _ = async {
        let transaction = transaction(&[SESSIONS, INDEX, INBOX], true).await?;
        let index = transaction.object_store(INDEX)?;
        let all = result_of(index.get_all_with_key(&range(url)?)).await?;
        let kept = Array::from(&all)
            .iter()
            .filter_map(|entry| {
                Some(Kept {
                    session: text(&entry, "session")?,
                    root: text(&entry, "root")?,
                    bytes: number(&entry, "bytes")? as u64,
                    viewed_at: number(&entry, "viewed_at")?,
                })
            })
            .collect::<Vec<_>>();
        let going = evictions_by_default(&kept);
        if going.is_empty() {
            return Ok(());
        }
        let sessions = transaction.object_store(SESSIONS)?;
        let inbox = transaction.object_store(INBOX)?;
        for session in going {
            let key = JsValue::from_str(&format!("{url}\n{session}"));
            sessions.delete(&key)?;
            index.delete(&key)?;
            inbox.delete(&key)?;
        }
        JsFuture::from(committed(&transaction)).await?;
        Ok::<_, JsValue>(())
    }
    .await;
}

/// What the service worker left for `session`: the daemon's answer to the
/// push that woke it, and what it asked with.
pub async fn read_inbox(url: &str, session: SessionId) -> Option<InboxEntry> {
    let record = async {
        let transaction = transaction(&[INBOX], false).await?;
        result_of(
            transaction
                .object_store(INBOX)?
                .get(&JsValue::from_str(&session_key(url, session))),
        )
        .await
    }
    .await
    .ok()?;
    Some(InboxEntry {
        cursor: number(&record, "cursor").map(|cursor| cursor as u64),
        cursor_timestamp: text(&record, "cursor_timestamp").and_then(|stamp| stamp.parse().ok()),
        answer: text(&record, "answer")?,
    })
}

/// Deletes what the service worker left for `session`.
pub async fn delete_inbox(url: &str, session: SessionId) {
    let _ = async {
        let transaction = transaction(&[INBOX], true).await?;
        transaction
            .object_store(INBOX)?
            .delete(&JsValue::from_str(&session_key(url, session)))?;
        JsFuture::from(committed(&transaction)).await?;
        Ok::<_, JsValue>(())
    }
    .await;
}

/// Tells the service worker which daemon pushes to this browser, `url` being
/// the address the page connects to, or that none does.
pub async fn write_push_daemon(url: Option<&str>) {
    let _ = async {
        let transaction = transaction(&[DAEMONS], true).await?;
        let store = transaction.object_store(DAEMONS)?;
        let key = JsValue::from_str(PUSH_DAEMON);
        match url.and_then(|url| Some((url, cookie_agent_client_state::shares::page_base(url)?))) {
            Some((url, base)) => store.put_with_key(
                &object(&[
                    ("url", JsValue::from_str(url)),
                    ("base", JsValue::from_str(&base)),
                ]),
                &key,
            )?,
            None => store.delete(&key)?,
        };
        JsFuture::from(committed(&transaction)).await?;
        Ok::<_, JsValue>(())
    }
    .await;
}
