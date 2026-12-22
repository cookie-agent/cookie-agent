# Processes and machines

The environment and the cgroup the processes of a runtime start in, how ACP
agents run, and how much one `transfer` call moves. How tables inherit and
when a change applies is on [config.toml](configuration.md). A runtime's
own `[runtimes.<id>.shell_environment]` and `[runtimes.<id>.processes]`
tables merge per key with the top-level ones instead of replacing them.

## Shell environment [shell_environment] {#shell_environment}

Give the processes a runtime starts the environment you have in a new
terminal on that machine (see the
[shell environment spec](../specs/shell-environment.md)). Complete
`config.toml`:

```toml
[shell_environment]
capture = "interactive"
timeout_ms = 10000
shell = ""
```

A daemon run as a service starts with the service manager's environment, and
a runtime started over ssh with sshd's, not your shell's. Your setup usually
lives in your shell's rc files instead: `PATH` entries, conda or micromamba,
nvm, API keys. So each runtime runs your shell once, on its own machine,
captures its environment, and starts every process of its work in it:

- the `bash` tool's commands, background calls included;
- stdio MCP servers;
- ACP agents;
- on the daemon's machine, plugins and the commands of
  [runtime templates](../runtimes/templates.md), such as `ssh`.

The daemon's and the runtime's own processes keep the environment they
started with. A process's configured `env` still applies over the captured
variables.

| Key | Type | Default | Description |
|---|---|---|---|
| `capture` | string | `"interactive"` | `"interactive"` runs `$SHELL -l -i`, which reads what a new terminal reads, including a `.bashrc` that returns early unless interactive, as Debian's and Ubuntu's do. `"login"` runs `$SHELL -l`, which misses such an rc file. `"off"` keeps the runtime's own environment. |
| `timeout_ms` | integer | `10000` | How long a capture may take before the runtime gives up and keeps its own environment. 0 or less waits indefinitely. |
| `shell` | string | `""` | The shell to capture with. Empty: the runtime's `$SHELL`, else `/bin/sh`. |

A runtime's own table, `local` and runtimes that dial in included, replaces
the keys it sets for that runtime and keeps the others:

```toml
[runtimes.labpc.shell_environment]
capture = "login"
```

### Functions and aliases

When the shell is bash, the capture also writes a snapshot of its options,
aliases, and functions, and the `bash` tool sources it before each command.
So `micromamba activate`, `conda`, `nvm use`, and your aliases work in a
command as they do at your prompt. Each command is still a fresh shell: an
environment activated in one command is gone in the next, so activate it in
the same command (`micromamba activate ucma && python train.py`). Shells
other than bash give the `bash` tool their variables only.

What was active where the daemon or runtime was started carries over: a
daemon started from a terminal with a conda environment active runs every
command in it.

### When it is captured

A runtime captures when it starts, which for the daemon's `local` runtime is
every daemon start, and again when its settings change and when the
configuration is reloaded (`cookie config reload`, or Reload in a client),
since you may have edited your rc files. A new capture applies to processes
started afterwards; running MCP servers, ACP agents, and plugins keep their
environment until they restart.

### When it fails

A capture that times out, or a shell that exits before printing its
environment, leaves the runtime's own environment, and the configuration
status (`cookie config status`, `/config` in the TUI, the web client's
settings) names the runtime and the reason until a capture succeeds.
Common causes:

- An rc file that `exec`s another shell or attaches to tmux. The capture sets
  `COOKIE_SHELL_CAPTURE=1`, so guard such a line:

  ```sh
  [ -z "$COOKIE_SHELL_CAPTURE" ] && exec tmux new -A -s main
  ```

- An rc file slower than `timeout_ms`: raise the timeout or use
  `capture = "login"`.

The capture runs your rc files with no terminal and nothing on standard
input, in a session of its own; what they leave running in it is ended when
the capture finishes.

Agents can read every exported variable, API keys included, as an agent in
your terminal can. Use `capture = "off"` to keep a runtime's processes on its
own environment.

## Processes [processes] {#processes}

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
runtime. The limit is set for the current boot (`systemctl --user
set-property --runtime`); runtimes on one machine share the slice, so the
last one to set it wins. Removing it lifts it at once only in the runtime
that set it; after a restart it stays until the next reboot or
`systemctl --user set-property --runtime cookie-jobs.slice MemoryHigh=infinity`.

### When memory runs out

On Linux the daemon checks memory once a minute. Its status warns when
RAM is nearly gone, both RAM and swap are running low, the daemon is near
its own memory limit, or tasks spend much of their time waiting for memory.
It names the largest jobs to help you decide what to stop. Full swap alone
is not a warning: idle pages can stay there long after RAM frees up.

A command whose process the kernel's OOM killer or systemd-oomd killed ends
with a note in its result that says so, read from the scope's journal, so
the agent knows not to just run it again. The scopes use
`OOMPolicy=continue` where systemd takes it (253 or later): the kernel's
OOM killer then kills one process, and the rest of the call or the agent
runs on.

### Restarts

A restart of the daemon or a runtime, by a crash or a clean stop, kills the
process group each interrupted call, agent, or server started in. What a
call detached with `setsid` keeps running in its scope: a long download or
training run survives an upgrade. Each started scope is recorded under
`$XDG_RUNTIME_DIR/cookie-agent/scopes/`, and the next runtime process kills
the groups that a gone one left.

Without scopes, everything an agent started runs in the service's cgroup
and dies with it, as `systemctl restart` stops the whole service.

## ACP agents [acp] {#acp}

Control how the daemon runs ACP agents, the external coding agents such as
Claude Code, Codex, and Antigravity CLI that runtimes host and that take a
session's turns over the Agent Client Protocol (see the
[ACP agents guide](../extend/acp-agents.md)). The agents themselves are
declared on their runtime, under
[`[runtimes.<id>.acp.agents.<agent>]`](../runtimes/tools.md#acp-agents), or
once for every runtime under `[acp.agents.<agent>]`. Complete `config.toml`:

```toml
[acp]
idle_shutdown_ms = 300000

[acp.agents.claude]
command = ["npx", "-y", "@agentclientprotocol/claude-agent-acp"]
description = "Claude Code"
tool_search = "agent"
```

| Key | Type | Default | Description |
|---|---|---|---|
| `idle_shutdown_ms` | integer | `300000` | How long an agent's process stays up with no turn in progress before the daemon stops it. Each agent runs one process per runtime, shared by its sessions; the next turn starts it again and resumes the session's ACP session. Must be at least 1. |
| `steering` | table | none | Override when cookie sends a steer to a running adapter. Keys are exact adapter names from `initialize` (`info.name` in v2, `agentInfo.name` in v1), not the declared agent IDs. Values are `adapter` or `after_tools`. An omitted name uses the [built-in policy](#steering-while-tools-run). |
| `agents.<agent>` | table | none | An ACP agent every runtime offers (all but `global`), run on each runtime's own machine. Its fields are those of a runtime's declaration: `command`, `env`, `description`, `enabled`, `cache_ttl`, `tool_search`. A runtime's own `[runtimes.<id>.acp.agents.<agent>]` of the same key replaces it on that runtime, with another command or `enabled = false` to leave it off there. |

### Steering while tools run

- **`adapter`**: Send the steer through ACP without a client-side tool wait.
  The adapter decides when to take it. This does not ask the adapter to
  interrupt a tool, and is the default where no exception is listed below.
- **`after_tools`**: Keep the steer in cookie's pending queue until the
  adapter's reported foreground tools finish and cookie's MCP bridge hands
  off outstanding replies. This is a fallback for adapters that would
  otherwise interrupt a tool. It does not wait on background work or delay
  Stop, and cannot guarantee insertion before the adapter's next model request.

Set an explicit override if your adapter needs different behavior:

```toml
[acp.steering]
"example-acp" = "after_tools"
"@agentclientprotocol/claude-agent-acp" = "adapter"
```

These adapters use `after_tools` by default, because a prompt sent while
they run a tool can interrupt it:

- `@agentclientprotocol/claude-agent-acp`, and its former name
  `@zed-industries/claude-code-acp`;
- `gemini-cli`, where a second prompt aborts the previous prompt and its
  in-flight tools; cookie waits for tools, but Gemini may still cancel the
  previous prompt and start a new one.

Every other adapter, Codex ACP, Antigravity CLI, and OpenCode included, uses
`adapter`.

## Transfers [transfer] {#transfer}

Complete `config.toml` limiting what one `transfer` call moves to 1 GiB:

```toml
[transfer]
max_bytes = 1073741824
```

| Key | Type | Default | Description |
|---|---|---|---|
| `max_bytes` | integer | `0` | The most bytes one transfer moves: a file's size or the size of a folder's tar archive, including headers and padding. `0` or less means no limit. |

[`transfer`](../reference/tools.md#transfer) copies a file or a folder to
one of a session's machines, from another of its machines or from an artifact
of its tree. The daemon relays the bytes between the two runtimes a chunk at a
time and keeps none of them, so the limit bounds the time a call takes and
what reaches the destination's disk, not the daemon's storage. A file over the
limit is refused before anyone is asked to approve the call; a folder, whose
size is known only as it is read, fails once it passes the limit and leaves
nothing at the destination. A folder copied within one runtime under a limit
is relayed through the daemon, which counts it, rather than copied by the
runtime on its own.

A regular file of **1 MiB or larger** between two dial-in runtimes streams
over HTTP: the sender uploads and the receiver downloads at the same time.
They use the same daemon address and TLS policy as their control
connections. A reverse proxy must forward `PUT` and `GET` on
`/_cookie/transfer` under the configured base path and stream both bodies
without buffering. No new listener or token needs to be configured.

Smaller files, and runtimes without the HTTP route, use WebSocket chunks. If
the HTTP route is unavailable before the daemon accepts any bytes, Cookie
can use the WebSocket route under the same approval. Once bytes have
arrived it does not silently restart the copy. If the connection is lost
during the final rename, check the destination before retrying: the file
may already be there.
