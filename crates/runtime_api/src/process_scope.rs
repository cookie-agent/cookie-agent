//! Starting the processes agents run in transient systemd scopes
//! (`docs/site/specs/job-scopes.md`).
//!
//! On Linux every process lives in the cgroup of the process that started
//! it. Under a systemd service that is the service's own, so when
//! systemd-oomd finds memory pressure it kills the whole service, the
//! runtime with every other job. [`launch`] puts each `bash` call, ACP agent,
//! and stdio MCP server in a scope of its own under `cookie-jobs.slice`, so
//! oomd kills only the job that thrashes. `systemd-run --user --scope`
//! moves itself into the new scope and then `exec`s the command, which
//! keeps its PID, environment, working directory, and pipes.
//!
//! Where scopes cannot work (no systemd user manager, another OS, or
//! `[processes] systemd_scopes = "off"`) processes start plainly, as
//! before.
//!
//! A daemon or runtime restart kills the process group a call, agent, or
//! server started in, and leaves running what it detached with `setsid`:
//! each scoped start records its unit and process group under
//! `$XDG_RUNTIME_DIR/cookie-agent/scopes/`, the record goes when the
//! process ends, and [`configure`] in a later runtime process kills the
//! groups whose runtime is gone.

use std::ffi::{OsStr, OsString};
use std::path::Path;

use crate::protocol::ProcessSettings;

/// How long a process group cookie stops gets between `SIGTERM` and
/// `SIGKILL`: a `bash` call cancelled or timed out, what a shell or an ACP
/// agent left when it exited, an ACP agent or MCP server stopped, and the
/// leftovers the restart sweep finds.
pub const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// Stops process group `group`: `SIGTERM` now, and `SIGKILL` after
/// [`STOP_GRACE`] if any of it is still there, on a thread of its own, so
/// the caller does not wait. `record`, the group's scope record, goes after
/// that, so a restart meanwhile still finds the group. Processes that left
/// the group with `setsid` keep running.
#[cfg(unix)]
pub fn stop_process_group(group: u32, record: Option<ScopeRecord>) {
    let Ok(group) = i32::try_from(group) else {
        return;
    };
    if group <= 1 {
        return;
    }
    // SAFETY: `kill` takes plain integers and touches no memory.
    if unsafe { libc::kill(-group, libc::SIGTERM) } != 0 {
        // No process is left in the group.
        return;
    }
    let follow_up = move || {
        std::thread::sleep(STOP_GRACE);
        // SAFETY: as above.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
        drop(record);
    };
    if let Err(error) = std::thread::Builder::new()
        .name("cookie-stop-group".into())
        .spawn(follow_up)
    {
        tracing::warn!(%error, group, "stopping a process group: no thread for the SIGKILL");
        // SAFETY: as above.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
}

/// What each running scope of this process holds, by unit, for the memory
/// warning to name ([`label`]).
static LABELS: std::sync::Mutex<Option<std::collections::HashMap<String, String>>> =
    std::sync::Mutex::new(None);

/// What the scope `unit` holds, as its start described it ("a bash job
/// (`cargo build`)", "the ACP agent claude"), while it runs.
#[must_use]
pub fn label(unit: &str) -> Option<String> {
    LABELS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()?
        .get(unit)
        .cloned()
}

/// The memory each scope in [`JOBS_SLICE`] uses, largest first, with the
/// slice's own use and memory pressure (`some avg10`), when scopes are on
/// this machine. Linux only.
#[must_use]
pub fn jobs_memory() -> Option<JobsMemory> {
    imp::jobs_memory()
}

/// What [`jobs_memory`] read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JobsMemory {
    /// What the slice holds ([`cgroup_memory_held`]).
    pub used: u64,
    /// The slice's `memory.pressure`, `some avg10`, in percent.
    pub pressure: f64,
    /// Each scope's unit and what it holds, largest first.
    pub scopes: Vec<(String, u64)>,
}

/// The memory a cgroup holds that only swap or a kill frees:
/// `memory.current` less its file cache (`memory.stat`'s `file`), which
/// the kernel drops under pressure, with tmpfs files (`shmem`) kept, as
/// they cannot be dropped. Builds fill the page cache of a scope with tens
/// of GiB that `memory.current` counts but that never makes memory run out.
#[cfg(target_os = "linux")]
#[must_use]
pub fn cgroup_memory_held(dir: &Path) -> Option<u64> {
    let current: u64 = std::fs::read_to_string(dir.join("memory.current"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let stat = std::fs::read_to_string(dir.join("memory.stat")).unwrap_or_default();
    let field = |name: &str| -> u64 {
        stat.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(0)
    };
    let dropped = field("file").saturating_sub(field("shmem"));
    Some(current.saturating_sub(dropped))
}

/// The slice every scope goes in. Its dash nests it in `cookie.slice`.
pub const JOBS_SLICE: &str = "cookie-jobs.slice";

/// What a scope holds; part of its unit name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScopeKind {
    /// One `bash` call.
    Bash,
    /// One ACP agent process and everything it runs.
    Acp,
    /// One stdio MCP server.
    Mcp,
}

impl ScopeKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Bash => "bash",
            Self::Acp => "acp",
            Self::Mcp => "mcp",
        }
    }
}

/// A program to start: the command itself, or `systemd-run` around it.
#[derive(Debug)]
pub struct Launch {
    program: OsString,
    args: Vec<OsString>,
    scope: Option<Scope>,
}

impl Launch {
    /// The program to start.
    #[must_use]
    pub fn program(&self) -> &OsStr {
        &self.program
    }

    /// Its arguments.
    #[must_use]
    pub fn args(&self) -> &[OsString] {
        &self.args
    }

    /// Replaces the program that runs: the command itself, or the one
    /// `systemd-run` `exec`s. A program named by a path into this process,
    /// such as `/proc/self/fd/<n>`, must be one `systemd-run` can open.
    pub fn set_program(&mut self, program: impl Into<OsString>) {
        let program = program.into();
        if self.scope.is_none() {
            self.program = program;
            return;
        }
        let inner = self
            .args
            .iter()
            .position(|arg| arg == "--")
            .map(|separator| separator + 1)
            .expect("a scoped launch's arguments end with `--` and the command");
        self.args[inner] = program;
    }

    /// A command that starts the program with its arguments.
    #[must_use]
    pub fn command(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.program);
        command.args(&self.args);
        command
    }

    /// Gives `command` what `systemd-run` needs to reach the user manager:
    /// the runtime's own `XDG_RUNTIME_DIR` and `DBUS_SESSION_BUS_ADDRESS`,
    /// which a captured shell environment may lack or hold stale. Call it
    /// after setting the command's own environment and working directory.
    /// Does nothing for a plain launch.
    ///
    /// # Errors
    ///
    /// The `ENOENT` a plain spawn would fail with when the command cannot
    /// be found on the command's `PATH` or from its working directory:
    /// `systemd-run` itself starts, so the spawn alone would not tell.
    pub fn finish(&self, command: &mut tokio::process::Command) -> std::io::Result<()> {
        if self.scope.is_none() {
            return Ok(());
        }
        let inner = self
            .args
            .iter()
            .position(|arg| arg == "--")
            .and_then(|separator| self.args.get(separator + 1));
        let std = command.as_std();
        let path = std
            .get_envs()
            .find(|(name, _)| *name == "PATH")
            .map_or_else(
                || std::env::var_os("PATH"),
                |(_, value)| value.map(ToOwned::to_owned),
            );
        if let Some(inner) = inner
            && !runnable(inner, path.as_deref(), std.get_current_dir())
        {
            return Err(std::io::Error::from_raw_os_error(2));
        }
        for name in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
            match std::env::var_os(name) {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        Ok(())
    }

    /// The scope, when the program starts in one.
    #[must_use]
    pub fn scope(&self) -> Option<&Scope> {
        self.scope.as_ref()
    }

    /// Takes the scope out, to keep with the started process.
    #[must_use]
    pub fn into_scope(self) -> Option<Scope> {
        self.scope
    }
}

/// The transient scope unit a process starts in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Scope {
    unit: String,
}

impl Scope {
    /// The unit's name, `cookie-<kind>-<runtime pid>-<random>.scope`.
    #[must_use]
    pub fn unit(&self) -> &str {
        &self.unit
    }

    /// Records that the process started in process group `process_group`,
    /// so that a later runtime process can kill the group if this one ends
    /// without doing so. The record goes when the returned guard drops.
    /// `label` says what the scope holds, for the memory warning.
    #[must_use]
    pub fn started(&self, process_group: u32, label: impl Into<String>) -> ScopeRecord {
        let mut record = imp::record(&self.unit, process_group);
        LABELS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_or_insert_with(Default::default)
            .insert(self.unit.clone(), label.into());
        record.unit = Some(self.unit.clone());
        record
    }

    /// Why the system killed processes in this scope, when the user's
    /// journal says it did: systemd-oomd or the kernel's OOM killer. Ask
    /// after a process ended by `SIGKILL` that the runtime did not send.
    pub async fn kill_reason(&self) -> Option<KillReason> {
        imp::kill_reason(&self.unit).await
    }
}

/// The record of a started scope; dropping it removes it.
#[derive(Debug)]
pub struct ScopeRecord {
    path: Option<std::path::PathBuf>,
    /// The unit whose label goes with the record.
    unit: Option<String>,
}

impl ScopeRecord {
    /// Moves the record out, leaving one that removes nothing: for a stop
    /// that keeps the record until its group is gone
    /// ([`stop_process_group`]).
    #[must_use]
    pub fn take(&mut self) -> Self {
        Self {
            path: self.path.take(),
            unit: self.unit.take(),
        }
    }
}

impl Drop for ScopeRecord {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
        if let Some(unit) = self.unit.take()
            && let Some(labels) = LABELS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_mut()
        {
            labels.remove(&unit);
        }
    }
}

/// Who killed processes in a scope for lack of memory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KillReason {
    /// systemd-oomd: memory pressure on the machine stayed high, and it
    /// killed everything in the scope.
    Oomd,
    /// The kernel's OOM killer: memory ran out, and it killed one process.
    KernelOom,
}

impl KillReason {
    /// A sentence for the model reading the tool result.
    #[must_use]
    pub const fn explanation(self) -> &'static str {
        match self {
            Self::Oomd => {
                "systemd-oomd killed it because memory on this machine ran low. Other jobs may \
                 have been using memory too; use less memory or run fewer jobs at once before \
                 trying again."
            }
            Self::KernelOom => {
                "the kernel's OOM killer killed a process of it because memory on this machine \
                 ran out. Use less memory or run fewer jobs at once before trying again."
            }
        }
    }
}

/// Sets how this process starts the processes agents run, applies
/// `jobs_memory_high` to [`JOBS_SLICE`], and, the first time, kills the
/// process groups that an earlier runtime process left in scopes. `None`,
/// as from a daemon older than runtime protocol 1.25.0, uses scopes where
/// they work, with no limit. Until it is called, processes start plainly.
pub fn configure(settings: Option<&ProcessSettings>) {
    imp::configure(settings.cloned().unwrap_or_default());
}

/// `program args` as they start: in a new scope of `kind` when scopes are
/// on and work here, else as they are.
#[must_use]
pub fn launch<I, S>(kind: ScopeKind, program: impl AsRef<OsStr>, args: I) -> Launch
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let program = program.as_ref().to_owned();
    let args: Vec<OsString> = args
        .into_iter()
        .map(|arg| arg.as_ref().to_owned())
        .collect();
    match imp::flags() {
        Some(flags) => {
            let unit = unit_name(kind, std::process::id(), &random_suffix());
            let mut wrapped = scope_args(&flags, &unit);
            wrapped.push(program);
            wrapped.extend(args);
            Launch {
                program: "systemd-run".into(),
                args: wrapped,
                scope: Some(Scope { unit }),
            }
        }
        None => Launch {
            program,
            args,
            scope: None,
        },
    }
}

/// Whether `exec` would find `program`: a name with a `/` from `cwd`, else
/// an executable file in one of `path`'s folders.
fn runnable(program: &OsStr, path: Option<&OsStr>, cwd: Option<&Path>) -> bool {
    fn executable(file: &Path) -> bool {
        std::fs::metadata(file).is_ok_and(|metadata| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            {
                metadata.is_file()
            }
        })
    }
    let name = Path::new(program);
    if program.to_string_lossy().contains('/') {
        return match cwd {
            Some(cwd) if name.is_relative() => executable(&cwd.join(name)),
            _ => executable(name),
        };
    }
    path.is_some_and(|path| {
        std::env::split_paths(path)
            .filter(|folder| !folder.as_os_str().is_empty())
            .any(|folder| executable(&folder.join(name)))
    })
}

/// Which optional `systemd-run` arguments this machine's systemd takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Flags {
    /// `--expand-environment=no` (systemd 254): without it, newer systemd
    /// expands `$VARS` in the command line itself.
    no_expand: bool,
    /// `OOMPolicy=continue` on a scope (systemd 253): a process the kernel
    /// kills for memory takes only itself, not the whole scope.
    oom_continue: bool,
}

/// The `systemd-run` arguments before the command.
fn scope_args(flags: &Flags, unit: &str) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["--user", "--scope", "--quiet", "--collect"]
        .into_iter()
        .map(Into::into)
        .collect();
    if flags.no_expand {
        args.push("--expand-environment=no".into());
    }
    args.extend(
        [
            "--slice",
            JOBS_SLICE,
            "--unit",
            unit,
            "--property",
            "MemoryAccounting=yes",
        ]
        .into_iter()
        .map(Into::into),
    );
    if flags.oom_continue {
        args.extend(
            ["--property", "OOMPolicy=continue"]
                .into_iter()
                .map(Into::into),
        );
    }
    args.push("--".into());
    args
}

fn unit_name(kind: ScopeKind, pid: u32, suffix: &str) -> String {
    format!("cookie-{}-{pid}-{suffix}.scope", kind.as_str())
}

/// The runtime PID in a unit name [`unit_name`] made.
fn unit_pid(unit: &str) -> Option<u32> {
    let rest = unit.strip_prefix("cookie-")?.strip_suffix(".scope")?;
    let mut parts = rest.split('-');
    let kind = parts.next()?;
    if !["bash", "acp", "mcp"].contains(&kind) {
        return None;
    }
    let pid = parts.next()?.parse().ok()?;
    let suffix = parts.next()?;
    (parts.next().is_none() && !suffix.is_empty()).then_some(pid)
}

fn random_suffix() -> String {
    let mut bytes = [0_u8; 4];
    if getrandom::getrandom(&mut bytes).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.subsec_nanos());
        bytes = nanos.to_le_bytes();
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The reason a unit's journal lines give for killing its processes.
fn reason_in_journal(text: &str) -> Option<KillReason> {
    if text.contains("systemd-oomd killed") {
        Some(KillReason::Oomd)
    } else if text.contains("killed by the OOM killer")
        // systemd words the kernel's kill either way; both have been seen
        // with systemd 255 (this way on GitHub's Ubuntu runners).
        || text.contains("OOM killer killed some processes")
    {
        Some(KillReason::KernelOom)
    } else {
        None
    }
}

/// The process group in a `/proc/<pid>/stat` line: the fifth field, the
/// third after the command name in parentheses.
fn stat_process_group(stat: &str) -> Option<i32> {
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(2)?.parse().ok()
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
    use std::time::{Duration, Instant};

    use super::{Flags, KillReason, ScopeRecord};
    use crate::protocol::{ProcessSettings, SystemdScopes};

    /// How long a probe's answer holds: the user bus can go (logout without
    /// linger) and come back.
    const PROBE_TTL: Duration = Duration::from_secs(60);

    #[derive(Default)]
    struct State {
        settings: Option<ProcessSettings>,
        /// The last probe's answer and when it was asked.
        probe: Option<(Option<Flags>, Instant)>,
        /// Whether a probe runs in the background now.
        probing: bool,
        /// Whether the degraded state was logged.
        warned: bool,
        /// Whether this process swept the scopes earlier runtimes left.
        swept: bool,
        /// The `MemoryHigh=` last set on the slice.
        applied_limit: Option<String>,
    }

    fn state() -> MutexGuard<'static, State> {
        static STATE: OnceLock<Mutex<State>> = OnceLock::new();
        STATE
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn configure(settings: ProcessSettings) {
        let enabled = settings.systemd_scopes == SystemdScopes::Auto;
        let sweep = {
            let mut state = state();
            state.settings = Some(settings.clone());
            !std::mem::replace(&mut state.swept, true)
        };
        if sweep {
            sweep_leftovers();
        }
        if !enabled {
            return;
        }
        let flags = probe_now();
        if flags.is_some() {
            apply_limit(&settings.jobs_memory_high);
        }
    }

    pub(super) fn flags() -> Option<Flags> {
        let stale = {
            let state = state();
            // Unconfigured, as in a process that hosts no runtime, starts
            // plainly.
            let enabled = state
                .settings
                .as_ref()
                .is_some_and(|settings| settings.systemd_scopes == SystemdScopes::Auto);
            if !enabled {
                return None;
            }
            match state.probe {
                Some((flags, at)) if at.elapsed() < PROBE_TTL => return flags,
                Some((flags, _)) if state.probing => return flags,
                Some((flags, _)) => Some(flags),
                None => None,
            }
        };
        match stale {
            // Answer with the old verdict and ask again in the background.
            Some(flags) => {
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    state().probing = true;
                    runtime.spawn_blocking(|| {
                        probe_now();
                    });
                }
                flags
            }
            None => probe_now(),
        }
    }

    /// Runs `systemd-run` with the arguments a launch would use, dropping
    /// the ones older systemd refuses, and records the answer.
    fn probe_now() -> Option<Flags> {
        let candidates = [
            Flags {
                no_expand: true,
                oom_continue: true,
            },
            Flags {
                no_expand: false,
                oom_continue: true,
            },
            Flags {
                no_expand: false,
                oom_continue: false,
            },
        ];
        let mut failure = String::new();
        let mut found = None;
        for flags in candidates {
            let unit = super::unit_name(
                super::ScopeKind::Bash,
                std::process::id(),
                &format!("probe{}", super::random_suffix()),
            );
            let mut args = super::scope_args(&flags, &unit);
            args.extend(["/bin/sh", "-c", "exit 0"].into_iter().map(Into::into));
            match std::process::Command::new("systemd-run")
                .args(&args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .output()
            {
                Ok(output) if output.status.success() => {
                    found = Some(flags);
                    break;
                }
                Ok(output) => {
                    failure = String::from_utf8_lossy(&output.stderr)
                        .lines()
                        .next()
                        .unwrap_or("systemd-run failed")
                        .to_owned();
                }
                Err(error) => {
                    failure = format!("systemd-run could not start: {error}");
                    break;
                }
            }
        }
        let mut state = state();
        state.probe = Some((found, Instant::now()));
        state.probing = false;
        if found.is_none() && !state.warned {
            state.warned = true;
            tracing::warn!(
                reason = %failure,
                "processes agents start share this process's cgroup, because \
                 `systemd-run --user --scope` does not work here; a job that exhausts memory can \
                 get this process killed by systemd-oomd"
            );
        }
        found
    }

    /// Sets `MemoryHigh=` on the jobs slice for this boot only; it takes
    /// even before the slice exists. With no limit configured it touches
    /// the slice only to lift a limit this process set, so a process
    /// without one (another runtime, a test) never lifts the daemon's.
    fn apply_limit(limit: &str) {
        let applied = state().applied_limit.clone();
        let value = if limit.is_empty() {
            match applied.as_deref() {
                None | Some("infinity") => return,
                Some(_) => "infinity",
            }
        } else {
            limit
        };
        if applied.as_deref() == Some(value) {
            return;
        }
        let result = std::process::Command::new("systemctl")
            .args([
                "--user",
                "set-property",
                "--runtime",
                super::JOBS_SLICE,
                &format!("MemoryHigh={value}"),
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .output();
        match result {
            Ok(output) if output.status.success() => {
                state().applied_limit = Some(value.to_owned());
            }
            Ok(output) => tracing::warn!(
                slice = super::JOBS_SLICE,
                limit = value,
                error = %String::from_utf8_lossy(&output.stderr).trim(),
                "setting the jobs slice's MemoryHigh failed"
            ),
            Err(error) => tracing::warn!(
                slice = super::JOBS_SLICE,
                limit = value,
                %error,
                "setting the jobs slice's MemoryHigh failed"
            ),
        }
    }

    /// `$XDG_RUNTIME_DIR/cookie-agent/scopes`, where started scopes are
    /// recorded. It lives as long as the scopes: until logout or reboot.
    pub(super) fn records_dir() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_RUNTIME_DIR")?;
        Some(PathBuf::from(base).join("cookie-agent").join("scopes"))
    }

    /// [`super::jobs_memory`]: the slice's directory is beside the
    /// runtime's own cgroup's `user@<uid>.service`, or that of the user
    /// running it.
    pub(super) fn jobs_memory() -> Option<super::JobsMemory> {
        let root = std::path::Path::new("/sys/fs/cgroup");
        let own = std::fs::read_to_string("/proc/self/cgroup").ok()?;
        let own = own
            .lines()
            .find_map(|line| line.strip_prefix("0::"))?
            .trim()
            .trim_start_matches('/');
        let manager = own
            .split('/')
            .position(|part| part.starts_with("user@") && part.ends_with(".service"))
            .map(|end| own.split('/').take(end + 1).collect::<Vec<_>>().join("/"))
            .or_else(|| {
                let status = std::fs::read_to_string("/proc/self/status").ok()?;
                let uid = status
                    .lines()
                    .find_map(|line| line.strip_prefix("Uid:"))?
                    .split_whitespace()
                    .next()?
                    .to_owned();
                Some(format!("user.slice/user-{uid}.slice/user@{uid}.service"))
            })?;
        let slice = root
            .join(manager)
            .join("cookie.slice")
            .join(super::JOBS_SLICE);
        let read_bytes = |dir: &std::path::Path| super::cgroup_memory_held(dir);
        let used = read_bytes(&slice)?;
        let pressure = std::fs::read_to_string(slice.join("memory.pressure"))
            .ok()
            .and_then(|pressure| {
                pressure
                    .lines()
                    .find_map(|line| line.strip_prefix("some "))?
                    .split_whitespace()
                    .find_map(|field| field.strip_prefix("avg10="))?
                    .parse()
                    .ok()
            })
            .unwrap_or(0.0);
        let mut scopes = std::fs::read_dir(&slice)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let unit = entry.file_name().to_str()?.to_owned();
                unit.ends_with(".scope")
                    .then(|| Some((unit, read_bytes(&entry.path())?)))
                    .flatten()
            })
            .collect::<Vec<_>>();
        scopes.sort_by_key(|scope| std::cmp::Reverse(scope.1));
        Some(super::JobsMemory {
            used,
            pressure,
            scopes,
        })
    }

    pub(super) fn record(unit: &str, process_group: u32) -> ScopeRecord {
        let Some(dir) = records_dir() else {
            return ScopeRecord {
                path: None,
                unit: None,
            };
        };
        let path = dir.join(unit);
        let written = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&path, process_group.to_string()));
        if let Err(error) = written {
            tracing::warn!(unit, %error, "recording a started scope failed");
            return ScopeRecord {
                path: None,
                unit: None,
            };
        }
        ScopeRecord {
            path: Some(path),
            unit: None,
        }
    }

    /// Stops the process groups recorded by runtime processes that are
    /// gone, each only where its processes are still in the recorded scope,
    /// so a reused group ID is never touched: `SIGTERM` now, and `SIGKILL`
    /// to what is still there after [`super::STOP_GRACE`], on a thread of
    /// its own so starting up does not wait. Processes that left the group,
    /// as `setsid` jobs do, keep running.
    pub(super) fn sweep_leftovers() {
        let Some(dir) = records_dir() else { return };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        let own = std::process::id();
        let mut leftovers: HashMap<i32, (String, PathBuf)> = HashMap::new();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(unit) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Some(pid) = super::unit_pid(&unit) else {
                continue;
            };
            if pid == own || alive(pid) {
                continue;
            }
            match std::fs::read_to_string(&path)
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
            {
                Some(group) if group > 1 => {
                    leftovers.insert(group, (unit, path));
                }
                _ => {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        if leftovers.is_empty() {
            return;
        }
        let terminated = signal_leftovers(&leftovers, libc::SIGTERM);
        let finish = move || {
            if terminated > 0 {
                std::thread::sleep(super::STOP_GRACE);
            }
            let killed = signal_leftovers(&leftovers, libc::SIGKILL);
            for (unit, path) in leftovers.into_values() {
                tracing::info!(unit, "stopped what an earlier runtime process left running");
                let _ = std::fs::remove_file(path);
            }
            if terminated > 0 || killed > 0 {
                tracing::info!(terminated, killed, "stopped processes of interrupted calls");
            }
        };
        if let Err(error) = std::thread::Builder::new()
            .name("cookie-scope-sweep".into())
            .spawn(finish)
        {
            tracing::warn!(%error, "starting the scope sweep's thread failed");
        }
    }

    /// Sends `signal` to every process still in one of `leftovers`'
    /// groups and scopes; returns how many.
    fn signal_leftovers(leftovers: &HashMap<i32, (String, PathBuf)>, signal: i32) -> usize {
        let Ok(processes) = std::fs::read_dir("/proc") else {
            return 0;
        };
        let mut signalled = 0_usize;
        for process in processes.flatten() {
            let Some(pid) = process
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<i32>().ok())
            else {
                continue;
            };
            let Some(group) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| super::stat_process_group(&stat))
            else {
                continue;
            };
            let Some((unit, _)) = leftovers.get(&group) else {
                continue;
            };
            let in_scope =
                std::fs::read_to_string(format!("/proc/{pid}/cgroup")).is_ok_and(|cgroup| {
                    cgroup
                        .lines()
                        .any(|line| line.ends_with(&format!("/{unit}")))
                });
            if in_scope {
                // SAFETY: `kill` takes plain integers and touches no memory.
                unsafe {
                    libc::kill(pid, signal);
                }
                signalled += 1;
            }
        }
        signalled
    }

    fn alive(pid: u32) -> bool {
        let Ok(pid) = i32::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 only checks that the process exists.
        let result = unsafe { libc::kill(pid, 0) };
        result == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    pub(super) async fn kill_reason(unit: &str) -> Option<KillReason> {
        // The manager logs the kill as it learns of it, which can be a
        // little after the process is reaped.
        for attempt in 0..4 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            let output = tokio::time::timeout(
                Duration::from_secs(2),
                tokio::process::Command::new("journalctl")
                    .args([
                        "--user",
                        "--unit",
                        unit,
                        "--output=cat",
                        "--no-pager",
                        "--quiet",
                    ])
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true)
                    .output(),
            )
            .await;
            let Ok(Ok(output)) = output else { return None };
            if let Some(reason) = super::reason_in_journal(&String::from_utf8_lossy(&output.stdout))
            {
                return Some(reason);
            }
        }
        None
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::{Flags, KillReason, ScopeRecord};
    use crate::protocol::ProcessSettings;

    pub(super) fn configure(_settings: ProcessSettings) {}

    pub(super) fn flags() -> Option<Flags> {
        None
    }

    pub(super) fn jobs_memory() -> Option<super::JobsMemory> {
        None
    }

    pub(super) fn record(_unit: &str, _process_group: u32) -> ScopeRecord {
        ScopeRecord {
            path: None,
            unit: None,
        }
    }

    pub(super) async fn kill_reason(_unit: &str) -> Option<KillReason> {
        None
    }
}

#[cfg(test)]
#[path = "process_scope/tests.rs"]
mod tests;
