# Processes [processes]

Keep a job that runs out of memory from taking the daemon down with it (see
the [job scopes spec](../specs/job-scopes.md)). Complete `config.toml`:

```toml
[processes]
systemd_scopes = "auto"
# jobs_memory_high = "100G"
```

On Linux every process lives in the cgroup of the process that started it.
For a daemon or runtime run as a systemd service, that is the service's own,
so the commands agents run, their `setsid` and `nohup` jobs included, share
it. When memory runs short, systemd-oomd kills a whole cgroup at a time:
one runaway job would take down the daemon, every agent, and every other
job with it.

So each runtime starts these in a transient systemd scope of their own,
under `cookie.slice/cookie-jobs.slice`:

- each `bash` call, background calls included;
- each ACP agent, with everything the agent runs itself;
- each stdio MCP server.

oomd then kills only the scope that thrashes. The process keeps its PID,
environment, working directory, and pipes; nothing else about how it runs
changes. `systemctl --user status cookie-jobs.slice` lists what agents are
running.

| Key | Type | Default | Description |
|---|---|---|---|
| `systemd_scopes` | string | `"auto"` | `"auto"` uses scopes where `systemd-run --user --scope` works: a systemd user manager is running for the user, as under `loginctl enable-linger` or a login session. Elsewhere (macOS, Windows, containers, no user manager) processes start plainly, as with `"off"`, and the runtime logs why once. |
| `jobs_memory_high` | string | none | A `MemoryHigh=` for `cookie-jobs.slice`, all the jobs together: a size (`100G`, or bytes with `K`, `M`, `G`, or `T`), a share of RAM (`80%`), or `infinity`. Past it the kernel slows the jobs and reclaims their memory instead of the rest of the machine's. None: no limit. |

A runtime's own `[runtimes.<id>.processes]` table, `local` and runtimes that
dial in included, replaces the keys it sets for that runtime and keeps the
others; `jobs_memory_high = "infinity"` lifts a top-level limit for one
runtime. A change takes effect at once for the processes started afterwards.
The limit is set for the current boot (`systemctl --user set-property
--runtime`); runtimes on one machine share the slice, so the last one to set
it wins. Removing it lifts it at once only in the runtime that set it; after
a restart it stays until the next reboot or `systemctl --user set-property
--runtime cookie-jobs.slice MemoryHigh=infinity`.

## When memory runs out

A command whose process the kernel's OOM killer or systemd-oomd killed ends
with a note in its result that says so, read from the scope's journal, so
the agent knows not to just run it again. The scopes use
`OOMPolicy=continue` where systemd takes it (253 or later): the kernel's
OOM killer then kills one process, and the rest of the call or the agent
runs on.

## Restarts

A restart of the daemon or a runtime, by a crash or a clean stop, kills the
process group each interrupted call, agent, or server started in. What a
call detached with `setsid` keeps running in its scope: a long download or
training run survives an upgrade. Each started scope is recorded under
`$XDG_RUNTIME_DIR/cookie-agent/scopes/`, and the next runtime process kills
the groups that a gone one left.

Without scopes, everything an agent started runs in the service's cgroup
and dies with it, as `systemctl restart` stops the whole service.
