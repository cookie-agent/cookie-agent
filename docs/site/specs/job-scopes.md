# Agent jobs in their own systemd scopes

Status: **implemented** (2026-12-12; runtime protocol 1.25.0), with the
user's decisions in [section 8](#8-decisions) and the implementation notes
in [section 9](#9-implementation-notes). The user guide is
[Processes](../engine/machines.md#processes).

## 1. Problem

On Linux every process an agent starts lives in the cgroup of the process
that started it. For the daemon running as a systemd user service, that is
`cookie-daemon.service`: the `bash` tool's commands, their `setsid nohup`
jobs, ACP agents and everything they run, MCP servers. systemd-oomd watches
memory pressure on the whole user manager (`user@<uid>.service`; Ubuntu's
default is `ManagedOOMMemoryPressure=kill` at 50% for 20 s), and when the
pressure stays high it kills the **whole cgroup** with the most reclaim
activity. With every job inside the daemon's unit, that cgroup is the
daemon's, so one runaway job takes down the daemon and every other job,
agent, and turn with it.

It happened twice on yunhao-labserver (125 GB RAM, 8 GB swap):

- **2026-12-07 04:00:44.** Memory 93% used, 190% committed, swap 89%;
  oomd reported 116.8 GB in `cookie-daemon.service`. About a dozen UniEnv
  agents were running perf work, one had just started
  `mj_write.py mujoco 4096`, and the 03:00 nightly cron was running.
- **2026-12-12 04:30:37.** Pressure 79% (avg10) against 39% (avg60): the
  spike began about 04:29:50. oomd reported 108.8 GB in the unit. Six
  `render.py` jobs, OptiX rechecks, a room-builder sweep, the nightly's MJX
  phase, and a cargo clippy-and-test check were running at once. Which
  process grew cannot be told: oomd logs only cgroups, and sysstat samples
  every 10 minutes.

`OOMPolicy=continue`, which the service pages already recommend
(`docs/site/daemon/persistent.md`, `docs/site/runtimes/service.md`), covers
only the kernel's OOM killer, which kills one process. It does nothing
against oomd, which kills cgroups.

## 2. Goals

1. A job that thrashes memory is the only thing oomd kills. The daemon, the
   runtime, and other agents' jobs keep running.
2. The agent whose job was killed is told why, so it does not just rerun it.
3. No change where it cannot apply: macOS, Windows, containers, machines
   without a systemd user manager. Those run as today.
4. Spawning stays fast enough not to matter (measured below).

Not goals: limiting how much memory a job may use (an optional collective
limit is decision D3, nothing per job), sandboxing, or changing how a
call is stopped.

## 3. The mechanism

`systemd-run --user --scope` asks the user manager for a new transient
scope unit, moves itself into it, then `exec`s the command. The command
keeps systemd-run's PID, environment, working directory, and stdio pipes,
so everything cookie does with the child today (process group, pipes,
`kill_on_drop`, kill by group) is unchanged. Only the cgroup differs.

```rust
/// Wraps `program args` in a transient systemd scope when scopes work on
/// this machine; otherwise returns the plain command.
fn scoped_command(kind: ScopeKind, program: &OsStr, args: &[OsString]) -> Command {
    if !SCOPES.available() {
        let mut command = Command::new(program);
        command.args(args);
        return command;
    }
    // `cookie-bash-<runtime pid>-<random>.scope`: random so a scope left
    // from an earlier process never collides ("Unit already exists").
    let unit = format!("cookie-{kind}-{}-{}.scope", std::process::id(), random_suffix());
    let mut command = Command::new("systemd-run");
    command
        .args(["--user", "--scope", "--quiet", "--collect",
               "--expand-environment=no", // systemd >= 254 would expand $VARS
               "--slice", "cookie-jobs.slice",
               "--unit", &unit,
               "-p", "MemoryAccounting=yes"])
        .args(SCOPES.slice_properties())  // D3, empty by default
        .arg("--")
        .arg(program)
        .args(args);
    command
}
```

`ScopeSupport::available()` runs
`systemd-run --user --scope --quiet --collect -- /bin/sh -c 'exit 0'` and
caches the answer for 60 seconds, both ways: the user bus can disappear
(no linger, logout) and appear later. When the probe fails, it logs one
warning per process that names the reason and the consequence ("agent jobs
share the daemon's cgroup; a job that exhausts memory can get the daemon
killed by systemd-oomd") and spawns plainly. Older systemd-run versions
reject `--expand-environment`; the probe retries without it and remembers.

### Which processes

All are in the runtime, so the daemon's own `local` runtime and
`cookie runtime serve` on other machines get the same treatment:

| Spawn site | Scope |
|---|---|
| `bash` tool, foreground and background (`BashExecutor::spawn`, `crates/coding_runtime/src/bash.rs`) | one per call |
| ACP agent processes (`AcpHost::start`, `crates/coding_runtime/src/acp_host.rs`) | one per agent process, which holds everything the agent runs itself (Claude Code's Bash tool, its background tasks) |
| stdio MCP servers (`crates/mcp/src/lib.rs`) | one per server |

On 12-12 most of the load came from ACP agents' own shells, so scoping only
cookie's `bash` tool would not have saved the daemon. Short helper
processes the daemon runs and waits for (thumbnails, the shell-environment
snapshot, `git` for the star check) stay unscoped.

### Grouping and the cost

Scopes go in one slice, `cookie-jobs.slice`, beside `app.slice` under the
user manager. `systemctl --user status cookie-jobs.slice` then lists every
running job, and the slice is where the optional collective limit (D3)
goes. On yunhao-labserver a scope added about 27 ms per spawn (20 runs:
0.05 s plain, 0.58 s scoped). An ACP agent or MCP server starts once, so
only `bash` calls pay it per call. If it ever matters, the runtime can call
the manager's `StartTransientUnit` over D-Bus itself, with the child's PID
after spawn, instead of running systemd-run.

### When oomd kills a job

oomd now picks the job's scope. The call ends as killed by `SIGKILL`; the
runtime then reads the scope's `Result` (`oom-kill` when oomd or the kernel
killed it; to be confirmed in phase 1) and the tool result says so:

```text
Killed by systemd-oomd: memory on this machine ran out (the job's scope was
using 61.2 GB). Other jobs were running too; reduce this job's memory or
run fewer at once before retrying.
```

An ACP agent killed this way ends its session's turn the way a crashed
agent process does today, with the same reason in the error.

### Stopping a call

Unchanged: a cancelled or timed-out call's process group is killed, and
processes that left the group with `setsid` keep running, as today. The
scope goes away by itself (`--collect`) once its last process exits.

## 4. Daemon and runtime restarts

Today a restart of the service (crash, oomd, `systemctl restart`, an
update) kills everything in its cgroup, `setsid nohup` jobs included.
Agents have learned to make long jobs resumable and restart them from a
scheduled check because of it. In scopes, jobs are no longer in the
service's cgroup, so what dies on a restart has to be chosen (D1).

Under the recommended choice (D1-B), on startup the runtime finds scopes
named `cookie-*-<pid>-*.scope` whose `<pid>` is not running (an earlier
runtime process), kills each one's original process group, and leaves the
rest of the scope running. The runtime knows each group when it spawns, so
it records `unit → process group` in a small file in its state directory
and removes the entry when the call ends. The cut-off call's own process
then dies as today (its pipe to the old daemon is gone anyway), and what it
detached survives.

The restart notice (`docs/site/specs/restart-recovery.md`, section 4)
changes its ACP line accordingly: "Your own process restarted too; its
shells and subagents were stopped, but jobs you started detached
(`setsid`/`nohup`) may still be running. Check before starting them
again." For cookie's `bash` background calls, the line naming them stays,
plus the same remark about detached jobs.

## 5. Configuration

```toml
[processes]
# "auto": use systemd scopes where `systemd-run --user --scope` works.
# "off": spawn plainly, as before.
systemd_scopes = "auto"
# Optional (D3): a MemoryHigh= for cookie-jobs.slice as a whole. Past it,
# the kernel throttles and reclaims from the jobs instead of the rest of
# the machine. Unset: no limit.
# jobs_memory_high = "100G"
```

Per runtime, like the rest of a runtime's settings.

## 6. How other agents handle this

Checked in the source on 2026-12-12 (shallow clones of each repository's
default branch):

- **Hermes Agent (Nous Research)** hit the same failure: oomd killed its
  whole gateway because commands ran in the gateway's service (their issue
  #70716). Its fix is this design:
  - background commands in `systemd-run --user --scope --collect
    --unit hermes-…` with `MemoryMax` = min(the gateway's own
    `memory.max`, half of RAM, 4 GiB);
  - foreground commands later in their own scope (`hermes-fg-<pid>-<rand>.scope`)
    with no limit, "the isolation alone protects the gateway";
  - only when the gateway runs under systemd (`INVOCATION_ID` set), with
    a probe cached for 60 s and a warning once when it falls back;
  - `--expand-environment=no`, random unit names, and a sweep of scopes
    whose gateway died from the gateway unit's `ExecStopPost`;
  - no `OOMPolicy=` on scopes: systemd before 253 rejects it there.
- **Codex** kills commands by process group and sandboxes them
  (bubblewrap or Landlock); its only resource limits are `RLIMIT_NOFILE`
  and `RLIMIT_CORE`. No cgroups.
- **Goose** and **OpenCode** use a process group with kill-on-drop or
  `detached`, as cookie does today. No memory isolation.
- **OpenHands** runs commands in a Docker sandbox by default, a separate
  cgroup by construction; nothing in its main repository limits memory.

Two differences from Hermes, on purpose: no per-job `MemoryMax` (renders and
builds here legitimately take 5–10 GB), and scopes wherever the probe works
rather than only under a systemd-supervised process (D2).

## 7. Phases and checks

**Phase 1: scopes.** `ScopeSupport`, the wrapper at the three spawn sites,
`[processes]`, the oomd result text, docs. Checks:

- A `bash` call's `/proc/self/cgroup` is a `cookie-bash-*.scope` under
  `cookie-jobs.slice`; an ACP agent's and an MCP server's likewise; a call
  run in the background, likewise.
- Pipes, exit codes, timeouts, cancellation, and process-group kills behave
  as before inside a scope.
- With `systemd-run` missing from `PATH`, or the user bus unreachable,
  calls run unscoped and one warning is logged.
- `systemd_scopes = "off"` spawns plainly.
- `oomctl dump` lists the job scopes as candidates under the user manager
  (checked by hand; making oomd fire on a shared machine is not a test).
- A scope a test kills with `systemctl --user kill --signal=SIGKILL` reports
  the result text's path; the exact `Result` value for an oomd kill is
  confirmed from a real one before the text claims oomd.

Tests that need a user manager skip without one (CI containers).

**Phase 2: restarts** (after D1). The `unit → process group` file, the
startup sweep, and the restart notice's wording. Checks: after a restart, a
leftover scope's original group is dead and a `setsid` child in it is
alive; a scope from the running process is never touched.

Docs in both phases: `docs/site/daemon/persistent.md` and
`docs/site/runtimes/service.md` explain scopes next to `OOMPolicy=continue`
(still useful where scopes are off), and the configuration reference gains
`[processes]`.

## 8. Decisions

The user accepted every recommendation on 2026-12-12:

- **D1. What a restart kills: B.** The cut-off call's process group and
  ACP agent processes die; jobs they detached with `setsid`/`nohup`
  survive. (Rejected: A, everything dies as before; C, nothing dies.)
- **D2. Where scopes are used: wherever the probe works**, including a
  runtime started over `ssh` and a daemon run from a terminal, not only
  under systemd as Hermes does.
- **D3. A limit for all jobs together: the `jobs_memory_high` option,
  unset by default.** No per-job limit.
- **D4. MCP servers: in scopes too**, one per server.

## 9. Implementation notes

`cookie_agent_runtime_api::process_scope` holds the mechanism; the three
spawn sites call `launch`, and the runtime calls `configure` at
`runtime/initialize` and `runtime/settings_changed`. Where the code
differs from the sections above:

- **The slice nests.** A dash in a slice name makes systemd nest it, so the
  scopes live in `cookie.slice/cookie-jobs.slice`.
- **`OOMPolicy=continue` on every scope** where systemd takes it (253 and
  later), which section 3 did not plan. Scopes default to `stop`: a single
  kernel OOM kill would otherwise stop the whole scope, an ACP agent with
  everything it runs. The probe drops it, and `--expand-environment=no`,
  on a systemd that refuses them.
- **The kill reason comes from the unit's journal**, not the scope's
  `Result`: with `OOMPolicy=continue` a kernel OOM kill leaves `Result`
  `success`, and `--collect` drops the unit once it ends. After a `SIGKILL`
  (or a shell's `137`) the runtime reads `journalctl --user --unit <scope>`
  for "systemd-oomd killed" or "killed by the OOM killer", for up to a
  second. A `bash` call that died gets the reason in its error; one whose
  shell lived on gets a `cookie:` line at the end of its output; an ACP
  agent's exit message carries it. MCP servers get scopes but no reason.
  Checked with a real kernel OOM kill in a scope capped at 64 MiB. A real
  systemd-oomd kill has not been seen yet: the 12-12 kill log listed leaf
  units two levels below the user manager as candidates, and the scopes are
  leaves one level deeper.
- **The pinned shell.** The `bash` tool runs a shell it opened at
  preparation as `/proc/self/fd/<n>`; inside a scope it runs
  `/proc/<runtime pid>/fd/<n>`, which `systemd-run` can open without
  inheriting the descriptor.
- **systemd-run's environment.** A captured shell environment may lack
  `XDG_RUNTIME_DIR` or hold a stale `DBUS_SESSION_BUS_ADDRESS`, so a scoped
  launch takes the runtime's own values of both; the command sees them too.
- **Unconfigured processes start plainly.** Until `configure` runs (a
  process that hosts no runtime, most tests) nothing is scoped. Settings
  without `processes`, from an older daemon, mean `auto`.
- **The limit** is set with `systemctl --user set-property --runtime`,
  which works before the slice exists and lasts until reboot. A runtime
  without a limit touches the slice only to lift one it set itself, so a
  second runtime or a test never lifts the daemon's.
- **Records** of started scopes are files under
  `$XDG_RUNTIME_DIR/cookie-agent/scopes/` named by unit, holding the process
  group. The sweep kills a gone runtime's group only in processes whose
  cgroup is still that unit, so a reused group ID is never touched.
- **The restart notice** says that what background calls or an ACP agent
  detached with `setsid` may still be running, and no longer that nothing
  is ([restart recovery](restart-recovery.md), section 4).
- **Stopping a group** (2026-12-14, approved by the user): wherever cookie
  stops processes it sends `SIGTERM` to the process group first and
  `SIGKILL` to what is left after `STOP_GRACE` (3 s), on a thread of its
  own, so nobody waits for it (`process_scope::stop_process_group`): a
  `bash` call cancelled or timed out (its shell is killed at once, so the
  call ends as fast as before), what a shell left when it exited, an ACP
  agent stopped (it gets the grace to exit before `SIGKILL`, inside the
  5 s `STOP_WAIT`), and the restart sweep. An MCP server's stop was
  graceful already (rmcp closes its input, then `SIGTERM`, then kills).
  The scope record stays until the `SIGKILL` follow-up, so a restart
  during the grace still sweeps the group.
- **An ACP agent or MCP server that exits on its own** (a crash) gets what
  it left in its process group stopped the same way. Before, only a stop
  killed the group, and the scope record went with the process, so the
  restart sweep never found the leftovers either.
- **The memory warning counts the jobs** (2026-12-14): the daemon's
  warning reads the memory held and `memory.pressure` of the daemon's
  cgroup and of `cookie-jobs.slice` together, and names the largest scopes
  (a GiB or more, at most three) by what the runtime said each holds when
  it started it (`process_scope::label`: "a bash job (`cargo build …`)",
  "the ACP agent claude", "the MCP server github"), or by unit for a scope
  another runtime process started. A `bash` scope names its command only:
  the runtime does not know the session that runs it. Without scopes
  nothing changes. "Held" is `memory.current` less the file cache the
  kernel drops under pressure (`memory.stat` `file` less `shmem`,
  `process_scope::cgroup_memory_held`): on 2026-12-14 the slice's
  `memory.current` was 94 GiB, 73 GiB of it build page cache, with 107 GiB
  of the machine's 125 GiB available, and counting it warned falsely.
- **When to warn** (2026-12-21): compare the daemon cgroup's held memory
  alone with its `memory.max`, if set. For the whole machine use `MemTotal`
  less `MemAvailable`, not the daemon's share. Warn earlier when both RAM
  and swap are nearly full, since systemd-oomd's `SwapUsedLimit` applies
  to both together. Swap alone neither starts nor prolongs a warning.
  High `some avg10` pressure in either the daemon or the jobs slice is an
  independent early warning, not a prediction of the monitored unit's
  sustained `full` pressure.
