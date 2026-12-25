//! Session storage layout v3 (`docs/site/specs/session-storage-v3.md`,
//! sections 4.1 and 4.4): every root filed under the UTC month of its id, and
//! one store-wide `layout.json`.

use jiff::{Timestamp, tz::TimeZone};
use serde::{Deserialize, Serialize};

use super::*;
use crate::status::StatusBoard;

/// Layout version written by this build.
pub const LAYOUT_VERSION: u32 = 3;
/// The activity journals' folder under `sessions/` (section 4.3).
pub const ACTIVITY_DIR: &str = "activity";
/// The runtime revision index, one for the whole store.
pub const RUNTIME_REVISIONS_FILE: &str = "runtime-revisions.jsonl";
/// A UTC calendar month, the name of a folder of roots (`2026-10`) and of
/// an activity journal (`2026-10.jsonl`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Month {
    year: i16,
    month: i8,
}

impl Month {
    /// The month `timestamp` falls in, in UTC.
    #[must_use]
    pub fn of(timestamp: Timestamp) -> Self {
        let date = timestamp.to_zoned(TimeZone::UTC).date();
        Self {
            year: date.year(),
            month: date.month(),
        }
    }

    /// The month of a UUIDv7 id's timestamp; `None` for any other id.
    #[must_use]
    pub fn of_id(id: SessionId) -> Option<Self> {
        if id.0.get_version_num() != 7 {
            return None;
        }
        let (seconds, _) = id.0.get_timestamp()?.to_unix();
        Timestamp::from_second(i64::try_from(seconds).ok()?)
            .ok()
            .map(Self::of)
    }

    /// Parses a folder or journal name, `yyyy-mm`.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let (year, month) = name.split_once('-')?;
        if year.len() != 4
            || month.len() != 2
            || !year
                .bytes()
                .chain(month.bytes())
                .all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        let year = year.parse::<i16>().ok()?;
        let month = month.parse::<i8>().ok()?;
        ((1..=9999).contains(&year) && (1..=12).contains(&month)).then_some(Self { year, month })
    }

    /// The month before this one.
    #[must_use]
    pub fn previous(self) -> Self {
        if self.month == 1 {
            Self {
                year: self.year - 1,
                month: 12,
            }
        } else {
            Self {
                year: self.year,
                month: self.month - 1,
            }
        }
    }

    /// The first instant of the month.
    #[must_use]
    pub fn start(self) -> Timestamp {
        jiff::civil::Date::new(self.year, self.month, 1)
            .and_then(|date| date.to_zoned(TimeZone::UTC))
            .map_or(Timestamp::MIN, |zoned| zoned.timestamp())
    }
}

impl std::fmt::Display for Month {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{:04}-{:02}", self.year, self.month)
    }
}

/// The month folders under `sessions_dir`, oldest first.
pub(super) fn month_dirs(sessions_dir: &Path) -> Vec<Month> {
    let mut months = fs::read_dir(sessions_dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().is_dir())
                .filter_map(|entry| Month::parse(entry.file_name().to_str()?))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    months.sort();
    months
}

/// The session-id-named folders in one month folder: roots by construction.
pub(super) fn month_root_ids(sessions_dir: &Path, month: Month) -> Vec<SessionId> {
    session_dir_ids(&sessions_dir.join(month.to_string()))
}

/// The session-id-named folders directly inside `directory`.
fn session_dir_ids(directory: &Path) -> Vec<SessionId> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut ids = entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().to_str()?.parse::<SessionId>().ok())
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

/// The folder of the root session `id` under `sessions_dir`: its id's month
/// for a UUIDv7 id. Any other id (none this build creates) is found in the
/// month folder that holds it, newest first; one that none holds would be
/// created now, in this month.
#[must_use]
pub fn root_dir_in(sessions_dir: &Path, id: SessionId) -> PathBuf {
    let month = Month::of_id(id)
        .or_else(|| find_root_month(sessions_dir, id))
        .unwrap_or_else(|| Month::of(Timestamp::now()));
    sessions_dir.join(month.to_string()).join(id.to_string())
}

/// The month folder holding the root `id`, searched newest first.
pub(super) fn find_root_month(sessions_dir: &Path, id: SessionId) -> Option<Month> {
    month_dirs(sessions_dir).into_iter().rev().find(|month| {
        sessions_dir
            .join(month.to_string())
            .join(id.to_string())
            .is_dir()
    })
}

/// `sessions/layout.json`: the layout and history format of the whole store.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StoreLayout {
    pub version: u32,
    #[serde(default)]
    pub history_format: u32,
    /// The version of the cookie build that wrote the file, which an older
    /// build refusing the store names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
}

impl StoreLayout {
    fn current() -> Self {
        Self {
            version: LAYOUT_VERSION,
            history_format: cookie_agent_protocol::HISTORY_FORMAT,
            build: Some(env!("CARGO_PKG_VERSION").to_owned()),
        }
    }
}

/// Brings the store at `sessions_dir` to this build's layout before
/// anything opens a session: refuses a newer store, stamps an older one, and
/// removes what an interrupted deletion left behind. Returns the roots whose
/// deletion stopped after its commit point, which the activity journal may
/// still list. A current store costs one read of `layout.json` and one
/// listing of `sessions/`.
pub(super) fn prepare(
    sessions_dir: &Path,
    board: &StatusBoard,
) -> Result<Vec<SessionId>, SessionError> {
    // A marker that does not read is treated as missing: the journals are
    // rebuilt.
    let existing = match read_layout(sessions_dir) {
        Err(SessionError::Json { path, source }) => {
            eprintln!(
                "cookie-agent: {} does not read ({source}); checking the store again",
                path.display()
            );
            None
        }
        existing => existing?,
    };
    if let Some(layout) = &existing {
        refuse_newer(sessions_dir, layout)?;
    }
    let laid_out = existing
        .as_ref()
        .is_some_and(|layout| layout.version == LAYOUT_VERSION);
    // Journals someone removed are rebuilt rather than listing nothing.
    if (!laid_out || !sessions_dir.join(ACTIVITY_DIR).is_dir())
        && !month_dirs(sessions_dir).is_empty()
    {
        eprintln!("cookie-agent: rebuilding the session activity journals");
        let _task = board.start("Rebuilding the session activity journals", true);
        super::activity::rebuild_journals(sessions_dir)?;
    }
    // A store of an older format is stamped with this build's, so an older
    // build refuses it; its logs stay as they are until each is opened for
    // writing (`docs/site/specs/session-setup.md` section 4.6).
    if !laid_out
        || existing
            .is_some_and(|layout| layout.history_format < cookie_agent_protocol::HISTORY_FORMAT)
    {
        write_layout(sessions_dir, &StoreLayout::current())?;
    }
    let deleted = delete::sweep_tombstones(sessions_dir);
    remove_staged_files(sessions_dir);
    Ok(deleted)
}

fn layout_path(sessions_dir: &Path) -> PathBuf {
    sessions_dir.join(LAYOUT_MARKER_FILE)
}

/// `sessions/layout.json`, or `None` before the first v3 start.
pub fn read_layout(sessions_dir: &Path) -> Result<Option<StoreLayout>, SessionError> {
    let path = layout_path(sessions_dir);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(SessionError::Io { path, source }),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| SessionError::Json { path, source })
}

/// Refuses a store a newer build laid out, naming the build it needs.
fn refuse_newer(sessions_dir: &Path, layout: &StoreLayout) -> Result<(), SessionError> {
    if layout.version <= LAYOUT_VERSION
        && layout.history_format <= cookie_agent_protocol::HISTORY_FORMAT
    {
        return Ok(());
    }
    Err(SessionError::NewerStore {
        path: sessions_dir.to_owned(),
        version: layout.version,
        history_format: layout.history_format,
        needed: layout.build.as_deref().map_or_else(
            || "a newer cookie build".to_owned(),
            |build| format!("cookie {build} or newer"),
        ),
    })
}

/// Writes `layout.json` durably: the file, then its directory.
fn write_layout(sessions_dir: &Path, layout: &StoreLayout) -> Result<(), SessionError> {
    let path = layout_path(sessions_dir);
    let bytes = serde_json::to_vec_pretty(layout).map_err(|source| SessionError::Json {
        path: path.clone(),
        source,
    })?;
    replace_cache_file(&path, &bytes, CacheSync::Durable)?;
    // The rename above syncs the directory on Unix; Windows has no
    // directory sync to offer beyond this best effort.
    fsync_directory(sessions_dir)?;
    Ok(())
}

/// The list entry of the root in `dir`: its `metadata`, or a fold of its
/// log when that does not read. `None` for a folder that is not a root
/// session at all.
pub(super) fn root_meta(root: SessionId, dir: &Path) -> Option<SessionMeta> {
    let meta = match read_cache(&meta_path(dir), &dir.join(EVENTS_FILE)) {
        Ok(meta) if meta.session_id == root => meta,
        _ => match EventLog::open_read_only(dir.join(EVENTS_FILE), root)
            .map_err(SessionError::from)
            .and_then(projection)
        {
            Ok(projection) => projection.meta.clone(),
            Err(error) => {
                eprintln!("cookie-agent: session {root} is not listed: {error}");
                return None;
            }
        },
    };
    matches!(meta.origin, SessionOrigin::Root).then_some(meta)
}

/// Removes the temporaries a replaced file staged in `directory` and a
/// crash left behind.
fn remove_staged_files(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') && name.ends_with(".tmp") && entry.path().is_file() {
            let _ = fs::remove_file(entry.path());
        }
    }
}
