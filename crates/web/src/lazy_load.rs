//! When to load a bundled script (highlight.js, KaTeX) the page fetches the
//! first time it needs one: once while it loads or after it has, and again
//! after a failed load, waiting longer after each failure, so a flaky
//! first load (a phone's network, a daemon restarting) does not leave the
//! page without it until a reload.

/// The wait after the first failed load, in ms; it doubles with each
/// failure after that, up to [`MOST_WAIT_MS`].
const FIRST_WAIT_MS: f64 = 1_000.0;
const MOST_WAIT_MS: f64 = 30_000.0;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Phase {
    /// Not loading, nor loaded: the next need starts a load, once
    /// `retry_at` has passed.
    #[default]
    Idle,
    /// Files are on their way: this many have not loaded or failed yet.
    Loading { outstanding: u8, failed: bool },
    /// Everything loaded.
    Loaded,
}

/// A script's loads: whether one may start, and what a load or a failure
/// of each of its files means.
#[derive(Clone, Copy, Debug, Default)]
pub struct Retry {
    phase: Phase,
    failures: u32,
    /// When a load may start again after a failure, in ms of
    /// [`crate::browser::now_ms`].
    retry_at: f64,
}

/// How an attempt ended, once its last file settled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Settled {
    /// Other files of the attempt are still on their way.
    Waiting,
    /// Every file loaded.
    Loaded,
    /// A file failed: the next need after the wait starts again.
    Failed,
}

impl Retry {
    /// Starts an attempt that loads `files` files at `now`, unless one is on
    /// its way, everything has loaded, or the wait after a failure has not
    /// passed.
    pub fn start(&mut self, now: f64, files: u8) -> bool {
        if self.phase != Phase::Idle || now < self.retry_at || files == 0 {
            return false;
        }
        self.phase = Phase::Loading {
            outstanding: files,
            failed: false,
        };
        true
    }

    /// One file of the attempt loaded (`ok`) or failed, at `now`.
    pub fn settle(&mut self, ok: bool, now: f64) -> Settled {
        let Phase::Loading {
            outstanding,
            failed,
        } = self.phase
        else {
            return Settled::Waiting;
        };
        let failed = failed || !ok;
        let outstanding = outstanding.saturating_sub(1);
        if outstanding > 0 {
            self.phase = Phase::Loading {
                outstanding,
                failed,
            };
            return Settled::Waiting;
        }
        if failed {
            self.failures = self.failures.saturating_add(1);
            let doublings = self.failures.saturating_sub(1).min(16);
            self.retry_at = now + (FIRST_WAIT_MS * f64::from(1_u32 << doublings)).min(MOST_WAIT_MS);
            self.phase = Phase::Idle;
            Settled::Failed
        } else {
            self.phase = Phase::Loaded;
            Settled::Loaded
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FIRST_WAIT_MS, MOST_WAIT_MS, Retry, Settled};

    #[test]
    fn a_load_starts_once_and_stays_loaded() {
        let mut retry = Retry::default();
        assert!(retry.start(0.0, 1));
        assert!(
            !retry.start(1.0, 1),
            "a second load while one is on its way"
        );
        assert_eq!(retry.settle(true, 2.0), Settled::Loaded);
        assert!(!retry.start(1e9, 1), "a load after everything loaded");
    }

    #[test]
    fn a_failure_waits_longer_each_time_then_tries_again() {
        let mut retry = Retry::default();
        let mut now = 0.0;
        let mut waits = Vec::new();
        for _ in 0..8 {
            assert!(retry.start(now, 1));
            assert_eq!(retry.settle(false, now), Settled::Failed);
            let wait = retry.retry_at - now;
            assert!(!retry.start(now + wait - 1.0, 1), "a retry before the wait");
            waits.push(wait);
            now += wait;
        }
        assert_eq!(waits[0], FIRST_WAIT_MS);
        assert_eq!(waits[1], FIRST_WAIT_MS * 2.0);
        assert!(waits.windows(2).all(|pair| pair[1] >= pair[0]));
        assert_eq!(waits.last().copied(), Some(MOST_WAIT_MS));
        // A load that works at last stays loaded.
        assert!(retry.start(now, 1));
        assert_eq!(retry.settle(true, now), Settled::Loaded);
        assert!(!retry.start(now + MOST_WAIT_MS, 1));
    }

    #[test]
    fn an_attempt_ends_with_its_last_file() {
        let mut retry = Retry::default();
        assert!(retry.start(0.0, 2));
        assert_eq!(retry.settle(false, 0.0), Settled::Waiting);
        assert!(
            !retry.start(5_000.0, 2),
            "a retry while a file is on its way"
        );
        assert_eq!(retry.settle(true, 0.0), Settled::Failed);
        // Only the file that failed is fetched again.
        assert!(retry.start(FIRST_WAIT_MS, 1));
        assert_eq!(retry.settle(true, FIRST_WAIT_MS), Settled::Loaded);
    }
}
