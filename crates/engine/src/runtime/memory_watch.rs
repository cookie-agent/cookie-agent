//! A warning before the system kills the daemon for memory.
//!
//! systemd-oomd kills a whole unit, the daemon and every agent with it,
//! when memory runs out: on 2026-12-12 subagents' builds took
//! `cookie-daemon.service` to 118 GB and it was killed, costing a restart
//! and a history conversion (UX review 2026-12-12, finding 11). The janitor
//! reads the daemon's cgroup once a minute (Linux only), with the slice the
//! jobs agents run live in since they got scopes of their own
//! (`docs/site/specs/job-scopes.md`), and, while memory is nearly gone,
//! shows a notice on the daemon's status, which clients show beside the
//! session, and logs it. The notice names the jobs that use the most.

use crate::status::{StatusBoard, StatusTask};

/// Memory held by the daemon and its jobs, and signs of memory shortage.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct MemoryReading {
    /// Bytes the daemon's cgroup and its jobs' slice hold, less the file
    /// cache the kernel drops under pressure
    /// (`process_scope::cgroup_memory_held`).
    pub(super) used: u64,
    /// Share of the daemon's `memory.max` used, excluding jobs in a
    /// separate slice. Zero when there is no limit.
    cgroup_per_mille: u64,
    /// The whole machine, including processes unrelated to the daemon.
    memory_per_mille: u64,
    swap_per_mille: u64,
    /// The share of the last 10 seconds some task stalled on memory, in
    /// percent (`memory.pressure`, `some avg10`), the higher of the daemon's
    /// cgroup and the jobs' slice.
    pub(super) pressure: f64,
    /// The jobs that use the most, with their use: at most
    /// [`LARGEST_NAMED`], each of [`LARGEST_AT_LEAST`] or more.
    pub(super) largest: Vec<(String, u64)>,
}

/// How many of the largest jobs the notice names.
#[cfg(any(target_os = "linux", test))]
const LARGEST_NAMED: usize = 3;
/// A job the notice names uses this much or more.
#[cfg(any(target_os = "linux", test))]
const LARGEST_AT_LEAST: u64 = 1 << 30;

/// The jobs a notice names, from each scope's unit and use, largest first:
/// what the runtime said the scope holds, or its unit when it did not.
#[cfg(any(target_os = "linux", test))]
pub(super) fn largest_jobs(
    scopes: &[(String, u64)],
    label: impl Fn(&str) -> Option<String>,
) -> Vec<(String, u64)> {
    let mut scopes = scopes.to_vec();
    scopes.sort_by_key(|scope| std::cmp::Reverse(scope.1));
    scopes
        .into_iter()
        .filter(|(_, used)| *used >= LARGEST_AT_LEAST)
        .take(LARGEST_NAMED)
        .map(|(unit, used)| (label(&unit).unwrap_or(unit), used))
        .collect()
}

/// Usage in per mille, PSI in percent. Warn earlier for a hard cgroup
/// cap than for the whole machine, where swap may still be available.
struct Thresholds {
    cgroup: u64,
    memory: u64,
    memory_and_swap: u64,
    pressure: f64,
}

const WARN: Thresholds = Thresholds {
    cgroup: 850,
    memory: 950,
    // oomd.conf(5): both must exceed SwapUsedLimit (default 90%) for
    // ManagedOOMSwap=kill. Idle pages can stay swapped out for days.
    memory_and_swap: 850,
    // Early signal, not oomd's sustained `full` PSI on a monitored unit.
    // Its limit and duration vary (e.g. 50% for 20 s on Ubuntu).
    pressure: 40.0,
};
/// Keep the notice until usage falls well below the warning lines.
const CLEAR: Thresholds = Thresholds {
    cgroup: 750,
    memory: 850,
    memory_and_swap: 750,
    pressure: 20.0,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cause {
    Cgroup,
    MemoryAndSwap,
    Memory,
    Pressure,
}

impl MemoryReading {
    fn cause(&self, thresholds: &Thresholds) -> Option<Cause> {
        if self.cgroup_per_mille >= thresholds.cgroup {
            Some(Cause::Cgroup)
        } else if self.memory_per_mille >= thresholds.memory_and_swap
            && self.swap_per_mille >= thresholds.memory_and_swap
        {
            Some(Cause::MemoryAndSwap)
        } else if self.memory_per_mille >= thresholds.memory {
            Some(Cause::Memory)
        } else if self.pressure >= thresholds.pressure {
            Some(Cause::Pressure)
        } else {
            None
        }
    }

    fn label(&self, cause: Cause) -> String {
        let gib = |bytes: u64| bytes as f64 / f64::from(1 << 30);
        let mut text = match cause {
            Cause::Cgroup => format!(
                "The daemon is close to its memory limit ({}% used)",
                self.cgroup_per_mille / 10
            ),
            Cause::MemoryAndSwap => format!(
                "Memory and swap are running out ({}% of RAM and {}% of swap used)",
                self.memory_per_mille / 10,
                self.swap_per_mille / 10
            ),
            Cause::Memory => format!(
                "Memory is running out ({}% of system RAM used)",
                self.memory_per_mille / 10
            ),
            Cause::Pressure => format!(
                "Memory pressure is high (tasks waited for memory {:.0}% of the last 10 seconds)",
                self.pressure
            ),
        };
        text.push_str(&format!(
            ": the daemon and its jobs use {:.0} GiB",
            gib(self.used)
        ));
        if !self.largest.is_empty() {
            let named = self
                .largest
                .iter()
                .map(|(job, used)| format!("{job} {:.0} GiB", gib(*used)))
                .collect::<Vec<_>>()
                .join(", ");
            text.push_str(&format!(" (largest: {named})"));
        }
        text.push_str("; the system may stop jobs or the daemon");
        text
    }
}

#[cfg(any(target_os = "linux", test))]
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
        // Prefer a new warning over one still in the hysteresis band.
        let cause = reading
            .cause(&WARN)
            .or_else(|| self.warning.as_ref().and_then(|_| reading.cause(&CLEAR)));
        match (&self.warning, cause) {
            (None, Some(cause)) => {
                let label = reading.label(cause);
                eprintln!("cookie-agent: {label}");
                self.warning = Some(board.start(label, false));
            }
            (Some(_), None) => {
                eprintln!("cookie-agent: memory use is back to normal");
                self.warning = None;
            }
            (Some(task), Some(cause)) => task.set_label(reading.label(cause)),
            (None, None) => {}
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
    let used = cookie_agent_runtime_api::process_scope::cgroup_memory_held(&dir)?;
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let pressure = std::fs::read_to_string(dir.join("memory.pressure"))
        .ok()
        .and_then(|pressure| some_avg10(&pressure))
        .unwrap_or(0.0);
    let cgroup_per_mille = std::fs::read_to_string(dir.join("memory.max"))
        .ok()
        .and_then(|max| max.trim().parse::<u64>().ok())
        .map_or(0, |limit| per_mille(used, limit));
    // The jobs live in a slice of their own where scopes work; without
    // one, they are in the daemon's cgroup and counted there.
    let jobs = cookie_agent_runtime_api::process_scope::jobs_memory();
    let (jobs_used, jobs_pressure, largest) = jobs.map_or((0, 0.0, Vec::new()), |jobs| {
        (
            jobs.used,
            jobs.pressure,
            largest_jobs(&jobs.scopes, cookie_agent_runtime_api::process_scope::label),
        )
    });
    Some(MemoryReading {
        used: used.saturating_add(jobs_used),
        cgroup_per_mille,
        memory_per_mille: usage(&meminfo, "MemTotal", "MemAvailable"),
        swap_per_mille: usage(&meminfo, "SwapTotal", "SwapFree"),
        pressure: pressure.max(jobs_pressure),
        largest,
    })
}

#[cfg(not(target_os = "linux"))]
fn read() -> Option<MemoryReading> {
    None
}

/// The cgroup v2 path in `/proc/self/cgroup` (its `0::` line).
#[cfg(any(target_os = "linux", test))]
pub(super) fn cgroup_path(cgroup: &str) -> Option<&str> {
    cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .map(str::trim)
}

/// Missing fields or no swap are not evidence of a shortage.
#[cfg(any(target_os = "linux", test))]
fn usage(meminfo: &str, total: &str, available: &str) -> u64 {
    match (
        meminfo_bytes(meminfo, total),
        meminfo_bytes(meminfo, available),
    ) {
        (Some(total), Some(available)) => per_mille(total.saturating_sub(available), total),
        _ => 0,
    }
}

/// A `/proc/meminfo` field, in bytes.
#[cfg(any(target_os = "linux", test))]
pub(super) fn meminfo_bytes(meminfo: &str, field: &str) -> Option<u64> {
    meminfo.lines().find_map(|line| {
        let rest = line.strip_prefix(field)?.strip_prefix(':')?;
        let kib = rest.split_whitespace().next()?.parse::<u64>().ok()?;
        kib.checked_mul(1024)
    })
}

/// The `some` line's `avg10` of a PSI file.
#[cfg(any(target_os = "linux", test))]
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

    fn reading(memory_per_mille: u64, swap_per_mille: u64, pressure: f64) -> MemoryReading {
        MemoryReading {
            memory_per_mille,
            swap_per_mille,
            pressure,
            ..MemoryReading::default()
        }
    }

    #[test]
    fn the_notice_names_the_largest_jobs_by_what_they_hold() {
        let scopes = [
            ("cookie-bash-1-a.scope".to_owned(), 2 * GIB),
            ("cookie-acp-1-b.scope".to_owned(), 29 * GIB),
            ("cookie-mcp-1-c.scope".to_owned(), GIB / 2),
            ("cookie-bash-1-d.scope".to_owned(), 38 * GIB),
            ("cookie-bash-1-e.scope".to_owned(), 3 * GIB),
        ];
        let label = |unit: &str| (unit == "cookie-acp-1-b.scope").then(|| "agent".to_owned());
        assert_eq!(
            largest_jobs(&scopes, label),
            vec![
                ("cookie-bash-1-d.scope".to_owned(), 38 * GIB),
                ("agent".to_owned(), 29 * GIB),
                ("cookie-bash-1-e.scope".to_owned(), 3 * GIB),
            ],
            "the three largest of a GiB or more, by label, else by unit"
        );
        let mut notice = reading(990, 0, 0.0);
        assert!(!notice.label(Cause::Memory).contains("cookie-"));
        notice.largest = largest_jobs(&scopes, label);
        assert!(notice.label(Cause::Memory).contains("agent"));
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
        assert_eq!(usage(meminfo, "SwapTotal", "SwapFree"), 0);
        let meminfo = "MemTotal: 1000 kB\nMemFree: 1 kB\nMemAvailable: 650 kB\nSwapTotal: 8 kB\nSwapFree: 0 kB\n";
        assert_eq!(usage(meminfo, "MemTotal", "MemAvailable"), 350);
        assert_eq!(usage(meminfo, "SwapTotal", "SwapFree"), 1000);
        let pressure = "some avg10=42.50 avg60=10.00 avg300=1.00 total=1\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(some_avg10(pressure), Some(42.5));
    }

    #[test]
    fn swap_only_matters_when_memory_is_also_short() {
        assert_eq!(reading(350, 1000, 0.0).cause(&WARN), None);
        assert_eq!(
            reading(990, 1000, 0.0).cause(&WARN),
            Some(Cause::MemoryAndSwap)
        );
        // The paired rule warns before memory alone would.
        let near = WARN.memory_and_swap.midpoint(WARN.memory);
        assert_eq!(reading(near, 0, 0.0).cause(&WARN), None);
        assert_eq!(
            reading(near, near, 0.0).cause(&WARN),
            Some(Cause::MemoryAndSwap)
        );
    }

    #[test]
    fn system_memory_cgroup_limit_and_pressure_warn_independently() {
        assert_eq!(reading(990, 0, 0.0).cause(&WARN), Some(Cause::Memory));
        let mut capped = reading(350, 0, 0.0);
        capped.cgroup_per_mille = 990;
        assert_eq!(capped.cause(&WARN), Some(Cause::Cgroup));
        assert_eq!(reading(350, 0, 90.0).cause(&WARN), Some(Cause::Pressure));
    }

    #[test]
    fn the_watch_shows_one_notice_until_memory_recovers() {
        let board = StatusBoard::default();
        let mut watch = MemoryWatch::default();
        let between = WARN.memory_and_swap.midpoint(CLEAR.memory_and_swap);
        watch.apply(reading(between, 1000, 0.0), &board);
        assert!(!watch.warning_shown());
        watch.apply(reading(990, 1000, 0.0), &board);
        assert!(watch.warning_shown());
        assert_eq!(board.status().tasks.len(), 1);
        assert!(!board.status().tasks[0].blocking);
        watch.apply(reading(between, 1000, 0.0), &board);
        assert_eq!(board.status().tasks.len(), 1);
        watch.apply(reading(350, 1000, 0.0), &board);
        assert!(!watch.warning_shown());
        assert!(board.status().tasks.is_empty());
    }
}
