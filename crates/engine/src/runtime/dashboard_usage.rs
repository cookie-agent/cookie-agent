//! Live, daemon-only usage accounting. Snapshots are independent of the session
//! store and never run on a session actor or while holding a session lock.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use cookie_agent_engine_store::usage::dashboard::{
    DashboardStore, Dimensions, Observation, Price, Quantity, Totals,
};
use cookie_agent_protocol::{
    AgentId, ModelKey, ResolvedModelRef, SessionId, Usage, WorkspaceUsageResult, WorkspaceUsageRow,
    WorkspaceUsageTotals,
};
use jiff::{Span, Timestamp, tz::TimeZone};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::Engine;

#[derive(Default)]
pub(super) struct DashboardUsage {
    running: Mutex<Option<Running>>,
    diagnostic: Arc<Mutex<Option<String>>>,
}

struct Running {
    store: Arc<DashboardStore>,
    snapshots_enabled: bool,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl DashboardUsage {
    pub(super) async fn start(&self, data_root: PathBuf, interval: Duration) {
        if self.store().is_some() {
            return;
        }
        let now = Timestamp::now();
        let snapshots_enabled = !interval.is_zero();
        let (store, save) = if !snapshots_enabled {
            (DashboardStore::memory(now), false)
        } else {
            let loaded = tokio::task::spawn_blocking(move || DashboardStore::open(&data_root, now))
                .await
                .map_err(|error| error.to_string())
                .and_then(|loaded| loaded.map_err(|error| error.to_string()));
            match loaded {
                Ok(store) => (store, true),
                Err(error) => {
                    update_diagnostic(
                        &self.diagnostic,
                        Some(format!(
                            "Usage snapshots unavailable; collecting usage in memory: {error}"
                        )),
                    );
                    (DashboardStore::memory(now), false)
                }
            }
        };
        let store = Arc::new(store);
        let cancel = CancellationToken::new();
        let task = save.then(|| {
            let store = Arc::clone(&store);
            let cancel = cancel.clone();
            let diagnostic = Arc::clone(&self.diagnostic);
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => break,
                        () = tokio::time::sleep(interval) => {}
                    }
                    save_snapshot(Arc::clone(&store), &diagnostic).await;
                }
            })
        });
        *lock(&self.running) = Some(Running {
            store,
            snapshots_enabled,
            cancel,
            task,
        });
    }

    fn store(&self) -> Option<Arc<DashboardStore>> {
        lock(&self.running)
            .as_ref()
            .map(|running| Arc::clone(&running.store))
    }

    pub(super) fn is_running(&self) -> bool {
        lock(&self.running).is_some()
    }

    pub(super) fn diagnostic(&self) -> Option<String> {
        lock(&self.diagnostic).clone()
    }

    fn view(&self, days: u8, now: Timestamp) -> Option<WorkspaceUsageResult> {
        let (store, snapshots_enabled) = {
            let running = lock(&self.running);
            let running = running.as_ref()?;
            (Arc::clone(&running.store), running.snapshots_enabled)
        };
        let today = now.to_zoned(TimeZone::UTC).date();
        let first_day = today.saturating_sub(Span::new().days(i32::from(days) - 1));
        let view = store.view(now);
        let first_row = view.rows.partition_point(|row| row.day < first_day);
        // Only at wire overflow, scale all paired counts by a common factor.
        // Size it for the whole selection, not the largest row, so any client
        // subset can sum them and keep the relative weights (up to rounding).
        let cache_input = view.rows[first_row..]
            .iter()
            .map(|row| row.totals.cache.input_tokens)
            .sum::<u128>();
        let cache_shift = (u128::BITS - cache_input.leading_zeros()).saturating_sub(u64::BITS);
        Some(WorkspaceUsageResult {
            today: today.to_string(),
            collection_started_at: view.collection_started_at,
            checkpointed_at: view.checkpointed_at,
            snapshots_enabled,
            snapshot_error: self.diagnostic(),
            rows: view
                .rows
                .into_iter()
                .skip(first_row)
                .map(|row| WorkspaceUsageRow {
                    day: row.day.to_string(),
                    project: row.dimensions.project,
                    agent: row.dimensions.agent,
                    model: row.dimensions.model,
                    totals: wire_totals(row.totals, cache_shift),
                })
                .collect(),
        })
    }

    pub(super) async fn stop(&self) {
        let running = lock(&self.running).take();
        if let Some(mut running) = running
            && let Some(task) = running.task.take()
        {
            running.cancel.cancel();
            // The loop may already be writing a checkpoint. Join it before
            // the final save and before releasing the snapshot's writer lock.
            let _ = task.await;
            save_snapshot(Arc::clone(&running.store), &self.diagnostic).await;
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

async fn save_snapshot(store: Arc<DashboardStore>, diagnostic: &Mutex<Option<String>>) {
    let result = tokio::task::spawn_blocking(move || store.snapshot(Timestamp::now()))
        .await
        .map_err(|error| error.to_string())
        .and_then(|saved| saved.map_err(|error| error.to_string()));
    update_diagnostic(
        diagnostic,
        result
            .err()
            .map(|error| format!("Usage snapshot could not be saved: {error}")),
    );
}

fn update_diagnostic(current: &Mutex<Option<String>>, diagnostic: Option<String>) {
    let mut current = lock(current);
    if *current != diagnostic {
        if let Some(message) = &diagnostic {
            eprintln!("cookie-agent: {message}");
        }
        *current = diagnostic;
    }
}

fn wire_totals(totals: Totals, cache_shift: u32) -> WorkspaceUsageTotals {
    // A sum outside the wire's integer range is at least this many tokens;
    // don't turn it into either a wrapped count or an unreported field.
    let tokens = |quantity: Quantity| {
        quantity
            .sum()
            .map(|sum| u64::try_from(sum).unwrap_or(u64::MAX))
    };
    let usd = |quantity: Quantity| quantity.sum().map(|pico_usd| pico_usd as f64 / 1e12);
    WorkspaceUsageTotals {
        completions: totals.completions,
        token_reports: totals.token_reports,
        priced: totals.cost.priced_count(),
        unpriced: totals.cost.unpriced,
        not_reported: totals.cost.not_reported,
        estimated_cost_usd: usd(totals.cost.estimated_pico_usd),
        reported_cost_usd: usd(totals.cost.reported_pico_usd),
        input_tokens: tokens(totals.tokens.input),
        output_tokens: tokens(totals.tokens.output),
        fresh_input_tokens: tokens(totals.tokens.fresh_input),
        cache_read_tokens: tokens(totals.tokens.cache_read),
        cache_write_tokens: tokens(totals.tokens.cache_write),
        reasoning_tokens: tokens(totals.tokens.reasoning),
        // `read_tokens <= input_tokens`, and the shift fits both into u64.
        cache_rate_read_tokens: (totals.cache.read_tokens >> cache_shift) as u64,
        cache_rate_input_tokens: (totals.cache.input_tokens >> cache_shift) as u64,
    }
}

impl Engine {
    /// Read live, observed usage for the last `days` UTC dates, including
    /// today. Unavailable outside a ready persistent daemon.
    #[must_use]
    pub fn workspace_usage(&self, days: u8) -> Option<WorkspaceUsageResult> {
        if !(1..=30).contains(&days) || !self.status_board().workspace_usage() {
            return None;
        }
        self.inner.dashboard_usage.view(days, Timestamp::now())
    }

    /// Enable the daemon-only collector on an engine built by a test fixture.
    #[cfg(test)]
    pub(crate) async fn start_dashboard_usage(&self) {
        self.inner
            .dashboard_usage
            .start(
                self.inner.store.data_root().to_owned(),
                self.inner.started_config.runtime.usage.snapshot_interval,
            )
            .await;
    }

    pub(crate) fn record_native_dashboard_usage(
        &self,
        session: SessionId,
        agent: &AgentId,
        model: &ResolvedModelRef,
        usage: &Usage,
        estimated_cost_pico_usd: Option<u64>,
    ) {
        let Some(store) = self.inner.dashboard_usage.store() else {
            return;
        };
        let model = ModelKey::new(model.provider_id.clone(), model.model_id.clone())
            .expect("resolved model identity is valid");
        self.record_dashboard_usage(
            &store,
            session,
            agent,
            Some(model),
            usage,
            estimated_cost_pico_usd.map(Price::Estimated),
        );
    }

    pub(crate) fn record_acp_dashboard_usage(
        &self,
        session: SessionId,
        agent: &AgentId,
        usage: &Usage,
        reported_cost_pico_usd: Option<u64>,
    ) {
        if let Some(store) = self.inner.dashboard_usage.store() {
            self.record_dashboard_usage(
                &store,
                session,
                agent,
                None,
                usage,
                reported_cost_pico_usd.map(Price::Reported),
            );
        }
    }

    fn record_dashboard_usage(
        &self,
        store: &DashboardStore,
        session: SessionId,
        agent: &AgentId,
        model: Option<ModelKey>,
        usage: &Usage,
        price: Option<Price>,
    ) {
        store.record(
            Timestamp::now(),
            Dimensions {
                project: self.inner.store.project_of_loaded_session(session),
                agent: agent.clone(),
                model,
            },
            &Observation {
                usage: usage.clone(),
                price,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::tests::support::private_tempdir;

    fn record(dashboard: &DashboardUsage) {
        dashboard.store().unwrap().record(
            Timestamp::now(),
            Dimensions {
                project: None,
                agent: AgentId::new("test").unwrap(),
                model: None,
            },
            &Observation::default(),
        );
    }

    #[test]
    fn workspace_usage_reads_the_inclusive_utc_window_and_metadata() {
        let dir = private_tempdir();
        let stamp = |text: &str| text.parse::<Timestamp>().unwrap();
        let started = stamp("2026-05-01T00:00:00Z");
        let now = stamp("2026-06-01T00:05:00Z");
        let store = DashboardStore::open(dir.path(), started).unwrap();
        let dimensions = Dimensions {
            project: Some(cookie_agent_protocol::ProjectId::new("test-project").unwrap()),
            agent: AgentId::new("test").unwrap(),
            model: Some("provider/model".parse().unwrap()),
        };
        for at in [
            "2026-05-02T23:59:59Z",      // Just outside the longest window.
            "2026-05-03T00:00:00Z",      // Exactly 29 dates before today.
            "2026-06-01T01:59:59+02:00", // May 31 in UTC.
        ] {
            store.record(stamp(at), dimensions.clone(), &Observation::default());
        }
        let checkpointed_at = stamp("2026-06-01T00:01:00Z");
        assert!(store.snapshot(checkpointed_at).unwrap());
        store.record(
            now,
            dimensions.clone(),
            &Observation {
                usage: Usage {
                    input_tokens: Some(15),
                    output_tokens: Some(0),
                    input_tokens_cache_read: Some(3),
                    input_tokens_cache_write: Some(2),
                    ..Usage::default()
                },
                price: Some(Price::Estimated(0)),
            },
        );
        store.record(
            now,
            dimensions.clone(),
            &Observation {
                // An unpaired cache report contributes to the token split,
                // but never the cache hit rate.
                usage: Usage {
                    input_tokens_cache_read: Some(3),
                    ..Usage::default()
                },
                price: None,
            },
        );
        store.record(
            now,
            dimensions.clone(),
            &Observation {
                price: Some(Price::Reported(1_250_000_000_000)),
                ..Observation::default()
            },
        );
        let dashboard = DashboardUsage {
            running: Mutex::new(Some(Running {
                store: Arc::new(store),
                snapshots_enabled: true,
                cancel: CancellationToken::new(),
                task: None,
            })),
            ..DashboardUsage::default()
        };

        let view = dashboard.view(30, now).unwrap();
        assert_eq!(view.today, "2026-06-01");
        assert_eq!(view.collection_started_at, started);
        assert_eq!(view.checkpointed_at, Some(checkpointed_at));
        assert!(view.snapshots_enabled);
        assert_eq!(view.snapshot_error, None);
        let days = |view: &WorkspaceUsageResult| {
            view.rows
                .iter()
                .map(|row| row.day.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(days(&view), ["2026-05-03", "2026-05-31", "2026-06-01"]);
        assert_eq!(
            days(&dashboard.view(2, now).unwrap()),
            ["2026-05-31", "2026-06-01"]
        );
        let today = dashboard.view(1, now).unwrap();
        assert_eq!(days(&today), ["2026-06-01"]);
        let row = &today.rows[0];
        assert_eq!(row.project, dimensions.project);
        assert_eq!(row.agent, dimensions.agent);
        assert_eq!(row.model, dimensions.model);
        assert_eq!(
            row.totals,
            WorkspaceUsageTotals {
                completions: 3,
                token_reports: 2,
                priced: 2,
                unpriced: 1,
                not_reported: 0,
                estimated_cost_usd: Some(0.0),
                reported_cost_usd: Some(1.25),
                input_tokens: Some(15),
                output_tokens: Some(0),
                fresh_input_tokens: Some(10),
                cache_read_tokens: Some(6),
                cache_write_tokens: Some(2),
                reasoning_tokens: None,
                cache_rate_read_tokens: 3,
                cache_rate_input_tokens: 15,
            }
        );
        assert_eq!(
            view.rows[0].totals,
            WorkspaceUsageTotals {
                completions: 1,
                not_reported: 1,
                ..WorkspaceUsageTotals::default()
            }
        );
    }

    #[tokio::test]
    async fn workspace_usage_preserves_absence_and_scales_overflowing_cache_pairs_together() {
        let dashboard = DashboardUsage::default();
        dashboard.start(PathBuf::new(), Duration::ZERO).await;
        let now = Timestamp::now();
        let store = dashboard.store().unwrap();
        let dimensions = |agent: &str| Dimensions {
            project: None,
            agent: AgentId::new(agent).unwrap(),
            model: None,
        };
        for (agent, input, read, price) in [
            (
                "big",
                u64::MAX,
                u64::MAX / 2,
                Some(Price::Estimated(u64::MAX)),
            ),
            ("big", u64::MAX, 1, Some(Price::Estimated(u64::MAX))),
            ("small", 20, 8, None),
        ] {
            store.record(
                now,
                dimensions(agent),
                &Observation {
                    usage: Usage {
                        input_tokens: Some(input),
                        input_tokens_cache_read: Some(read),
                        ..Usage::default()
                    },
                    price,
                },
            );
        }

        let view = dashboard.view(1, now).unwrap();
        let big = &view.rows[0].totals;
        assert_eq!(big.input_tokens, Some(u64::MAX));
        assert_eq!(big.output_tokens, None);
        assert_eq!(
            big.estimated_cost_usd,
            Some((2 * u128::from(u64::MAX)) as f64 / 1e12)
        );
        // One bit would fit the largest row, but the sum of both rows
        // needs a two-bit shift. Both rows use that same shift.
        assert_eq!(big.cache_rate_input_tokens, u64::MAX / 2);
        assert_eq!(big.cache_rate_read_tokens, (u64::MAX / 2 + 1) / 4);
        let small = &view.rows[1].totals;
        assert_eq!(small.cache_rate_input_tokens, 5);
        assert_eq!(small.cache_rate_read_tokens, 2);
        assert!(
            big.cache_rate_input_tokens
                .checked_add(small.cache_rate_input_tokens)
                .is_some()
        );
    }

    #[tokio::test]
    async fn zero_interval_does_not_read_or_replace_existing_snapshot() {
        let dir = private_tempdir();
        let path = dir.path().join("usage.json");
        std::fs::write(&path, b"old snapshot").unwrap();
        let dashboard = DashboardUsage::default();
        dashboard.start(dir.path().to_owned(), Duration::ZERO).await;
        assert!(dashboard.diagnostic().is_none());
        record(&dashboard);
        assert_eq!(
            dashboard.store().unwrap().view(Timestamp::now()).rows.len(),
            1
        );
        dashboard.stop().await;
        assert_eq!(std::fs::read(path).unwrap(), b"old snapshot");
    }

    #[tokio::test(start_paused = true)]
    async fn daemon_checkpoints_dirty_work_before_shutdown() {
        let dir = private_tempdir();
        let path = dir.path().join("usage.json");
        let dashboard = DashboardUsage::default();
        let interval = Duration::from_secs(60);
        dashboard.start(dir.path().to_owned(), interval).await;
        record(&dashboard);
        tokio::task::yield_now().await;
        assert!(!path.exists());
        tokio::time::advance(interval).await;
        // The checkpoint does real disk IO on the blocking pool. Use a wall
        // clock watchdog for it, rather than giving it a few executor polls.
        tokio::time::resume();
        tokio::time::timeout(Duration::from_secs(5), async {
            while !path.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("dirty aggregate checkpointed at the configured interval");
        record(&dashboard);
        dashboard.stop().await;
        let now = Timestamp::now();
        let restored = DashboardStore::open(dir.path(), now).unwrap().view(now);
        assert_eq!(
            restored
                .rows
                .iter()
                .map(|r| r.totals.completions)
                .sum::<u64>(),
            2
        );
    }

    #[tokio::test]
    async fn bad_checkpoint_leaves_the_daemon_collecting_in_memory() {
        let dir = private_tempdir();
        let path = dir.path().join("usage.json");
        std::fs::write(&path, b"not JSON").unwrap();
        let dashboard = DashboardUsage::default();
        dashboard
            .start(dir.path().to_owned(), Duration::from_secs(60))
            .await;
        record(&dashboard);
        let view = dashboard.view(30, Timestamp::now()).unwrap();
        assert!(
            view.snapshots_enabled,
            "configured even after startup fallback"
        );
        assert!(
            view.snapshot_error
                .unwrap()
                .contains("collecting usage in memory")
        );
        assert_eq!(view.checkpointed_at, None);
        assert_eq!(view.rows.len(), 1);
        dashboard.stop().await;
        assert_eq!(std::fs::read(path).unwrap(), b"not JSON");
    }
}
