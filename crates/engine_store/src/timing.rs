//! Lock waits and log syncs, timed for the measurement step of the store
//! locks spec (`docs/site/specs/store-locks-and-durability.md`, section 5).
//!
//! Every wait and sync is counted per [`Meter`]. One over [`SLOW`] is
//! logged as it happens, naming what it was for; [`take_summary`] reports
//! each meter's count, total, and longest since it was last called.

use std::{
    fmt::Write as _,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

/// A wait or a sync this long is logged on its own.
pub const SLOW: Duration = Duration::from_millis(250);

/// What is timed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Meter {
    /// A command's wait for the engine's residency lock.
    ResidencyWait,
    /// How long the residency lock was held: a command opening its session,
    /// or the idle janitor draining a session before evicting it.
    ResidencyHold,
    /// A structural change's wait for the store's mutation lock, exclusive.
    MutationExclusiveWait,
    /// A session write's wait for the store's mutation lock, shared.
    MutationSharedWait,
    /// A session write's wait for its session's slot.
    SessionSlotWait,
    /// One `fdatasync` of a session log.
    LogSync,
}

const METERS: [Meter; 6] = [
    Meter::ResidencyWait,
    Meter::ResidencyHold,
    Meter::MutationExclusiveWait,
    Meter::MutationSharedWait,
    Meter::SessionSlotWait,
    Meter::LogSync,
];

impl Meter {
    fn name(self) -> &'static str {
        match self {
            Self::ResidencyWait => "residency lock wait",
            Self::ResidencyHold => "residency lock hold",
            Self::MutationExclusiveWait => "store lock wait (exclusive)",
            Self::MutationSharedWait => "store lock wait (shared)",
            Self::SessionSlotWait => "session slot wait",
            Self::LogSync => "log sync",
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

struct Counters {
    count: AtomicU64,
    total_micros: AtomicU64,
    max_micros: AtomicU64,
    slow: AtomicU64,
}

#[allow(clippy::declare_interior_mutable_const)]
const ZERO: Counters = Counters {
    count: AtomicU64::new(0),
    total_micros: AtomicU64::new(0),
    max_micros: AtomicU64::new(0),
    slow: AtomicU64::new(0),
};

static COUNTERS: [Counters; METERS.len()] = [ZERO; METERS.len()];

/// Records one wait or sync of `meter` that took `elapsed`, and logs it when
/// it took [`SLOW`] or longer, with what `subject` names.
pub fn record(meter: Meter, elapsed: Duration, subject: impl FnOnce() -> String) {
    let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
    let counters = &COUNTERS[meter.index()];
    counters.count.fetch_add(1, Ordering::Relaxed);
    counters.total_micros.fetch_add(micros, Ordering::Relaxed);
    counters.max_micros.fetch_max(micros, Ordering::Relaxed);
    if elapsed >= SLOW {
        counters.slow.fetch_add(1, Ordering::Relaxed);
        // A wait for the store's lock names what held it meanwhile.
        let blocked_by = match meter {
            Meter::MutationExclusiveWait | Meter::MutationSharedWait | Meter::SessionSlotWait => {
                blockers(elapsed)
            }
            _ => String::new(),
        };
        let blocked_by = if blocked_by.is_empty() {
            blocked_by
        } else {
            format!("; held by {blocked_by}")
        };
        eprintln!(
            "cookie-agent: slow {}: {} ms ({}{blocked_by})",
            meter.name(),
            elapsed.as_millis(),
            subject()
        );
    }
}

/// The longest holds of the store's mutation lock released lately, newest
/// last: what a slow wait for the lock names as its cause.
static LONG_HOLDS: std::sync::Mutex<std::collections::VecDeque<LongHold>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

/// How many recent long holds are kept.
const LONG_HOLDS_KEPT: usize = 8;

struct LongHold {
    released: Instant,
    held: Duration,
    what: String,
}

/// Notes that `what` held the store's mutation lock for `held`, which ended
/// now. Only a hold of [`SLOW`] or longer is kept, so a fast hold costs
/// nothing but the comparison.
pub fn note_hold(held: Duration, what: impl FnOnce() -> String) {
    if held < SLOW {
        return;
    }
    let mut holds = LONG_HOLDS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if holds.len() == LONG_HOLDS_KEPT {
        holds.pop_front();
    }
    holds.push_back(LongHold {
        released: Instant::now(),
        held,
        what: what(),
    });
}

/// What held the lock during a wait that took `waited` and ended now: the
/// long holds released meanwhile, longest first.
fn blockers(waited: Duration) -> String {
    let Some(started) = Instant::now().checked_sub(waited) else {
        return String::new();
    };
    let holds = LONG_HOLDS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut during = holds
        .iter()
        .filter(|hold| hold.released >= started)
        .collect::<Vec<_>>();
    during.sort_by_key(|hold| std::cmp::Reverse(hold.held));
    let mut named = String::new();
    for hold in during.iter().take(3) {
        if !named.is_empty() {
            named.push_str(", ");
        }
        let _ = write!(named, "{} for {} ms", hold.what, hold.held.as_millis());
    }
    named
}

/// Runs `work` and records how long it took as `meter`.
pub fn time<T>(meter: Meter, subject: impl FnOnce() -> String, work: impl FnOnce() -> T) -> T {
    let started = Instant::now();
    let value = work();
    record(meter, started.elapsed(), subject);
    value
}

/// Each meter's count, total, longest, and slow count since the last call,
/// one line, or `None` when nothing was recorded. Resets the counters.
pub fn take_summary() -> Option<String> {
    let mut line = String::new();
    for meter in METERS {
        let counters = &COUNTERS[meter.index()];
        let count = counters.count.swap(0, Ordering::Relaxed);
        let total = counters.total_micros.swap(0, Ordering::Relaxed);
        let max = counters.max_micros.swap(0, Ordering::Relaxed);
        let slow = counters.slow.swap(0, Ordering::Relaxed);
        if count == 0 {
            continue;
        }
        if !line.is_empty() {
            line.push_str("; ");
        }
        let _ = write!(
            line,
            "{}: {count}, {} ms in all, longest {} ms, {slow} slow",
            meter.name(),
            total / 1000,
            max / 1000
        );
    }
    (!line.is_empty()).then_some(line)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{Meter, SLOW, blockers, note_hold, record, take_summary};

    /// A slow wait names the long holds that ended while it waited, and
    /// only those.
    #[test]
    fn a_slow_wait_names_the_long_holds_released_meanwhile() {
        note_hold(SLOW / 2, || "a short write of blocker-test-short".into());
        note_hold(SLOW * 4, || "a write of blocker-test-long".into());
        let named = blockers(std::time::Duration::from_secs(5));
        assert!(named.contains("blocker-test-long"), "{named}");
        assert!(!named.contains("blocker-test-short"), "{named}");
        std::thread::sleep(std::time::Duration::from_millis(20));
        let later = blockers(std::time::Duration::from_millis(10));
        assert!(!later.contains("blocker-test-long"), "{later}");
    }

    /// The counters are global and other tests of this crate record log
    /// syncs, so this uses the residency meters, which only the engine
    /// records.
    #[test]
    fn a_summary_reports_each_meter_and_resets() {
        record(Meter::ResidencyHold, Duration::from_millis(3), String::new);
        record(Meter::ResidencyHold, Duration::from_millis(7), String::new);
        record(Meter::ResidencyWait, Duration::from_millis(300), || {
            "a session".into()
        });
        let summary = take_summary().expect("a summary");
        assert!(
            summary.contains("residency lock hold: 2, 10 ms in all, longest 7 ms, 0 slow"),
            "{summary}"
        );
        assert!(
            summary.contains("residency lock wait: 1, 300 ms in all, longest 300 ms, 1 slow"),
            "{summary}"
        );
        let after = take_summary().unwrap_or_default();
        assert!(!after.contains("residency"), "{after}");
    }
}
