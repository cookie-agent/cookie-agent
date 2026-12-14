//! A warning before the system kills the daemon for memory.
//!
//! systemd-oomd kills a whole unit, the daemon and every agent with it,
//! when memory runs out: on 2026-12-12 subagents' builds took
//! `cookie-daemon.service` to 118 GB and it was killed, costing a restart
//! and a history conversion (UX review 2026-12-12, finding 11). The janitor
//! reads the daemon's cgroup once a minute (Linux only) and, while memory is
//! nearly gone, shows a notice on the daemon's status, which clients show
//! beside the session, and logs it.

use crate::status::{StatusBoard, StatusTask};

/// One reading of the daemon's memory: its cgroup's use and limit, the
/// system's swap, and the cgroup's memory pressure.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct MemoryReading {
    /// Bytes the daemon's cgroup uses (`memory.current`).
    pub(super) used: u64,
    /// The cgroup's `memory.max`, or the machine's memory when it has none.
    pub(super) limit: u64,
    pub(super) swap_total: u64,
    pub(super) swap_free: u64,
    /// The share of the last 10 seconds some task of the cgroup stalled on
    /// memory, in percent (`memory.pressure`, `some avg10`).
    pub(super) pressure: f64,
}

/// Warn at this share of the limit used, or of swap used, in per mille.
const WARN_USED_PER_MILLE: u64 = 850;
const WARN_SWAP_PER_MILLE: u64 = 750;
/// Warn at this memory pressure, in percent: systemd-oomd's default kills
/// at 60 % held for 30 s.
const WARN_PRESSURE: f64 = 40.0;
/// A warning ends only below these, so a reading near the line does not
/// flicker it.
const CLEAR_USED_PER_MILLE: u64 = 750;
const CLEAR_SWAP_PER_MILLE: u64 = 600;
const CLEAR_PRESSURE: f64 = 20.0;

impl MemoryReading {
    fn used_per_mille(&self) -> u64 {
        per_mille(self.used, self.limit)
    }

    fn swap_per_mille(&self) -> u64 {
        per_mille(
            self.swap_total.saturating_sub(self.swap_free),
            self.swap_total,
        )
    }

    /// Whether this reading starts a warning.
    pub(super) fn warns(&self) -> bool {
        self.used_per_mille() >= WARN_USED_PER_MILLE
            || self.swap_per_mille() >= WARN_SWAP_PER_MILLE
            || self.pressure >= WARN_PRESSURE
    }

    /// Whether this reading ends a warning already shown.
    pub(super) fn clears(&self) -> bool {
        self.used_per_mille() < CLEAR_USED_PER_MILLE
            && self.swap_per_mille() < CLEAR_SWAP_PER_MILLE
            && self.pressure < CLEAR_PRESSURE
    }

    /// The notice: what is short, in GiB.
    pub(super) fn label(&self) -> String {
        let gib = |bytes: u64| bytes as f64 / f64::from(1 << 30);
        let mut text = format!(
            "Memory is running out: the daemon and its jobs use {:.0} GiB of {:.0} GiB",
            gib(self.used),
            gib(self.limit)
        );
        if self.swap_total > 0 && self.swap_per_mille() >= CLEAR_SWAP_PER_MILLE {
            text.push_str(&format!(
                ", swap {:.0} of {:.0} GiB",
                gib(self.swap_total.saturating_sub(self.swap_free)),
                gib(self.swap_total)
            ));
        }
        text.push_str("; the system may stop them all");
        text
    }
}

fn per_mille(part: u64, whole: u64) -> u64 {
    if whole == 0 {
        return 0;
    }
    u64::try_from(u128::from(part) * 1000 / u128::from(whole)).unwrap_or(u64::MAX)
}

/// The warning shown now, if any.
#[derive(Default)]
pub(super) struct MemoryWatch {
    warning: Option<StatusTask>,
}

impl MemoryWatch {
    /// Reads the daemon's memory and shows, updates, or ends the warning.
    pub(super) fn check(&mut self, board: &StatusBoard) {
        if let Some(reading) = read() {
            self.apply(reading, board);
        }
    }

    pub(super) fn apply(&mut self, reading: MemoryReading, board: &StatusBoard) {
        match &self.warning {
            None if reading.warns() => {
                let label = reading.label();
                eprintln!("cookie-agent: {label}");
                self.warning = Some(board.start(label, false));
            }
            Some(_) if reading.clears() => {
                eprintln!("cookie-agent: memory use is back to normal");
                self.warning = None;
            }
            Some(task) => task.set_label(reading.label()),
            None => {}
        }
    }

    #[cfg(test)]
    pub(super) fn warning_shown(&self) -> bool {
        self.warning.is_some()
    }
}

#[cfg(target_os = "linux")]
fn read() -> Option<MemoryReading> {
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = cgroup_path(&cgroup)?;
    let dir = std::path::Path::new("/sys/fs/cgroup").join(path.trim_start_matches('/'));
    let used = std::fs::read_to_string(dir.join("memory.current"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let limit = std::fs::read_to_string(dir.join("memory.max"))
        .ok()
        .and_then(|max| max.trim().parse::<u64>().ok())
        .or_else(|| meminfo_bytes(&meminfo, "MemTotal"))?;
    let pressure = std::fs::read_to_string(dir.join("memory.pressure"))
        .ok()
        .and_then(|pressure| some_avg10(&pressure))
        .unwrap_or(0.0);
    Some(MemoryReading {
        used,
        limit,
        swap_total: meminfo_bytes(&meminfo, "SwapTotal").unwrap_or(0),
        swap_free: meminfo_bytes(&meminfo, "SwapFree").unwrap_or(0),
        pressure,
    })
}

#[cfg(not(target_os = "linux"))]
fn read() -> Option<MemoryReading> {
    None
}

/// The cgroup v2 path in `/proc/self/cgroup` (its `0::` line).
pub(super) fn cgroup_path(cgroup: &str) -> Option<&str> {
    cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::trim)
}

/// A `/proc/meminfo` field, in bytes.
pub(super) fn meminfo_bytes(meminfo: &str, field: &str) -> Option<u64> {
    meminfo.lines().find_map(|line| {
        let rest = line.strip_prefix(field)?.strip_prefix(':')?;
        let kib = rest.split_whitespace().next()?.parse::<u64>().ok()?;
        kib.checked_mul(1024)
    })
}

/// The `some` line's `avg10` of a PSI file.
pub(super) fn some_avg10(pressure: &str) -> Option<f64> {
    pressure
        .lines()
        .find_map(|line| line.strip_prefix("some "))?
        .split_whitespace()
        .find_map(|field| field.strip_prefix("avg10="))?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    fn reading(used: u64, swap_used: u64, pressure: f64) -> MemoryReading {
        MemoryReading {
            used: used * GIB,
            limit: 100 * GIB,
            swap_total: 8 * GIB,
            swap_free: 8 * GIB - swap_used * GIB,
            pressure,
        }
    }

    #[test]
    fn the_files_read_as_the_kernel_writes_them() {
        assert_eq!(
            cgroup_path("0::/user.slice/app.slice/cookie-daemon.service\n"),
            Some("/user.slice/app.slice/cookie-daemon.service")
        );
        let meminfo = "MemTotal:       131558712 kB\nSwapTotal:       8388604 kB\n";
        assert_eq!(meminfo_bytes(meminfo, "MemTotal"), Some(131_558_712 * 1024));
        assert_eq!(meminfo_bytes(meminfo, "SwapFree"), None);
        let pressure = "some avg10=42.50 avg60=10.00 avg300=1.00 total=1\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(some_avg10(pressure), Some(42.5));
    }

    #[test]
    fn the_warning_starts_near_the_limit_and_ends_well_below_it() {
        assert!(!reading(84, 0, 0.0).warns());
        assert!(reading(85, 0, 0.0).warns());
        assert!(reading(10, 6, 0.0).warns(), "swap three quarters used");
        assert!(reading(10, 0, 40.0).warns(), "pressure");
        assert!(!reading(80, 0, 0.0).clears(), "between the lines it stays");
        assert!(reading(74, 0, 0.0).clears());
        assert!(!reading(10, 5, 0.0).clears());
        assert!(!reading(10, 0, 25.0).clears());
    }

    #[test]
    fn the_watch_shows_one_notice_until_memory_recovers() {
        let board = StatusBoard::default();
        let mut watch = MemoryWatch::default();
        watch.apply(reading(90, 0, 0.0), &board);
        assert!(watch.warning_shown());
        assert_eq!(board.status().tasks.len(), 1);
        assert!(!board.status().tasks[0].blocking);
        watch.apply(reading(80, 0, 0.0), &board);
        assert_eq!(board.status().tasks.len(), 1);
        watch.apply(reading(50, 0, 0.0), &board);
        assert!(!watch.warning_shown());
        assert!(board.status().tasks.is_empty());
    }
}
