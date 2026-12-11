use std::{collections::BTreeMap, io, path::Path, sync::Mutex};

use cookie_agent_protocol::{AgentId, ModelKey, ProjectId};
use jiff::{Span, Timestamp, civil::Date, tz::TimeZone};
use serde::{Deserialize, Serialize};

use super::{Observation, Totals, snapshot::SnapshotFile};

/// Attribution at the time of the completion, not the session's current
/// project or model selection. `None` is unassigned project or unknown model.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Dimensions {
    pub project: Option<ProjectId>,
    pub agent: AgentId,
    pub model: Option<ModelKey>,
}

/// All activity attributed to one UTC day and set of dimensions.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Row {
    pub day: Date,
    pub dimensions: Dimensions,
    pub totals: Totals,
}

/// A consistent copy of the retained activity and collection metadata.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DashboardView {
    pub collection_started_at: Timestamp,
    /// Last successful disk snapshot, or `None` if there hasn't been one.
    pub checkpointed_at: Option<Timestamp>,
    /// Nonempty rows ordered by day, then dimensions, oldest first.
    pub rows: Vec<Row>,
}

/// Live, daemon-wide aggregates. There is no per-completion log or backfill.
#[derive(Debug)]
pub struct DashboardStore {
    state: Mutex<State>,
    disk: Option<SnapshotFile>,
    // Checkpoints serialize with one another, not with model completions.
    saving: Mutex<()>,
}

impl DashboardStore {
    /// Starts a new collection without reading, writing or locking anything on disk.
    pub fn memory(now: Timestamp) -> Self {
        Self::new(State::empty(now), None)
    }

    /// Owns the snapshot until dropped and loads only `data_root/usage.json`.
    /// On error the caller can report the failure and start a memory-only store.
    pub fn open(data_root: &Path, now: Timestamp) -> io::Result<Self> {
        let disk = SnapshotFile::open(data_root)?;
        let mut state = match disk.read()? {
            Some(state) => state,
            None => State::empty(now),
        };
        state.advance(now);
        Ok(Self::new(state, Some(disk)))
    }

    fn new(state: State, disk: Option<SnapshotFile>) -> Self {
        Self {
            state: Mutex::new(state),
            disk,
            saving: Mutex::new(()),
        }
    }

    /// Folds a completion into its UTC day. Out-of-order completions can add to
    /// a retained day, but cannot bring back days already aged out.
    pub fn record(&self, now: Timestamp, dimensions: Dimensions, observation: &Observation) {
        let mut state = self.state.lock().expect("usage dashboard state");
        state.advance(now);
        let day = utc_day(now);
        if day < oldest_day(utc_day(state.latest_at)) {
            return;
        }
        state.collection_started_at = state.collection_started_at.min(now);
        state
            .days
            .entry(day)
            .or_default()
            .entry(dimensions)
            .or_default()
            .record(observation);
        state.dirty = true;
    }

    /// Reads the inclusive 30 UTC days ending on the given date, including
    /// completions that have not been checkpointed yet.
    pub fn view(&self, now: Timestamp) -> DashboardView {
        let mut state = self.state.lock().expect("usage dashboard state");
        state.advance(now);
        let today = utc_day(now);
        DashboardView {
            collection_started_at: state.collection_started_at,
            checkpointed_at: state.checkpointed_at,
            rows: collect_rows(state.days.range(oldest_day(today)..=today)),
        }
    }

    /// Returns the same retained rows as [`Self::view`], without metadata.
    pub fn rows(&self, now: Timestamp) -> Vec<Row> {
        self.view(now).rows
    }

    /// Writes a complete checkpoint only when the store has disk ownership and
    /// there are changes. `Ok(false)` means clean or memory-only. A failure
    /// leaves the pending changes dirty for the next attempt.
    pub fn snapshot(&self, now: Timestamp) -> io::Result<bool> {
        let Some(disk) = &self.disk else {
            return Ok(false);
        };
        self.save(now, |view| disk.replace(view))
    }

    fn save(
        &self,
        now: Timestamp,
        replace: impl FnOnce(&DashboardView) -> io::Result<()>,
    ) -> io::Result<bool> {
        let _saving = self.saving.lock().expect("usage dashboard snapshot writer");
        let view = {
            let mut state = self.state.lock().expect("usage dashboard state");
            state.advance(now);
            if !state.dirty {
                return Ok(false);
            }
            let view = DashboardView {
                collection_started_at: state.collection_started_at,
                checkpointed_at: Some(state.latest_at),
                rows: collect_rows(state.days.iter()),
            };
            // Any later record sets this again, even if the write succeeds.
            state.dirty = false;
            view
        };
        let result = replace(&view);
        let mut state = self.state.lock().expect("usage dashboard state");
        if result.is_ok() {
            state.checkpointed_at = view.checkpointed_at;
        } else {
            state.dirty = true;
        }
        result.map(|()| true)
    }
}

type DayRows = BTreeMap<Dimensions, Totals>;

#[derive(Debug)]
pub(super) struct State {
    pub(super) days: BTreeMap<Date, DayRows>,
    pub(super) collection_started_at: Timestamp,
    pub(super) checkpointed_at: Option<Timestamp>,
    // Advance the retention horizon monotonically: records may arrive in a
    // different order than their supplied wall-clock times.
    pub(super) latest_at: Timestamp,
    pub(super) dirty: bool,
}

impl State {
    fn empty(now: Timestamp) -> Self {
        Self {
            days: BTreeMap::new(),
            collection_started_at: now,
            checkpointed_at: None,
            latest_at: now,
            dirty: false,
        }
    }

    fn advance(&mut self, now: Timestamp) {
        if now <= self.latest_at {
            return;
        }
        let previous_day = utc_day(self.latest_at);
        self.latest_at = now;
        let today = utc_day(now);
        if today > previous_day {
            let cutoff = oldest_day(today);
            if self
                .days
                .first_key_value()
                .is_some_and(|(&day, _)| day < cutoff)
            {
                self.days = self.days.split_off(&cutoff);
                self.dirty = true;
            }
        }
    }
}

fn collect_rows<'a>(days: impl IntoIterator<Item = (&'a Date, &'a DayRows)>) -> Vec<Row> {
    days.into_iter()
        .flat_map(|(&day, rows)| {
            rows.iter().map(move |(dimensions, &totals)| Row {
                day,
                dimensions: dimensions.clone(),
                totals,
            })
        })
        .collect()
}

pub(super) fn utc_day(at: Timestamp) -> Date {
    at.to_zoned(TimeZone::UTC).date()
}

pub(super) fn oldest_day(today: Date) -> Date {
    today.saturating_sub(Span::new().days(29))
}

#[cfg(test)]
mod tests;
