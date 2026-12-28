# Command line

This page is the reference for the `cookie` command: every subcommand and
option, how commands find a daemon, and how they exit, then headless runs with
`cookie run` in detail. Interactive work happens in the
[terminal UI](tui.md) or the [web client](web.md), and
[Persistent daemon](../daemon/persistent.md) covers running `cookie daemon` and
attaching clients to it.

## Commands

| Command | What it does |
|---|---|
| [`cookie`](#cookie) | The terminal UI, on a daemon already running on this machine or in this process |
| [`cookie run`](#cookie-run) | Run one prompt without the TUI |
| [`cookie daemon`](#cookie-daemon) | Serve the client protocol, the web page, and dial-in runtimes |
| [`cookie daemon restart`](#cookie-daemon-restart) | Restart a running daemon, once idle or at once |
| [`cookie daemon status`](#cookie-daemon-status) | Show whether the daemon is starting, ready, or stopping, and what it is busy with |
| [`cookie attach`](#cookie-attach) | The terminal UI on a running daemon, here or elsewhere |
| [`cookie web`](#cookie-web) | Print the daemon's web page address with its token |
| [`cookie onboard`](#cookie-onboard) | Set up a daemon: a provider, the default, small, and utility models, and its URL |
| [`cookie connect`](#cookie-connect), [`cookie disconnect`](#cookie-disconnect) | Store or remove a managed provider connection |
| [`cookie runtime serve`](#cookie-runtime-serve) | Serve this machine's `coding` runtime over stdio or by dialing in |
| [`cookie runtime mcp-bridge`](#cookie-runtime-mcp-bridge) | Connect an ACP agent's MCP client to cookie's tools (run by a runtime) |
| [`cookie config`](#cookie-config) | Read and change the daemon's `config.toml` and agent documents |
| [`cookie machine`](#cookie-machine) | List and regroup the machines the daemon's runtimes run on |
| [`cookie memory`](#cookie-memory) | List, edit, and delete the daemon's memories |
| [`cookie project`](#cookie-project) | List, create, rename, delete, and edit the daemon's projects |
| [`cookie cron`](#cookie-cron) | List, create, edit, run, and delete the daemon's cron jobs |
| [`cookie webhook`](#cookie-webhook) | List, create, edit, test, rotate, and delete the daemon's webhooks |
| [`cookie forward`](#cookie-forward) | List, make, share, and delete the daemon's forwards |
| [`cookie share`](#cookie-share) | List, make, and revoke the daemon's share links |
| [`cookie skills`](#cookie-skills) | List the daemon's skills, refresh the official ones, and check skills |
| [`cookie agents`](#cookie-agents) | List the daemon's agents, refresh the official ones, and check agent documents |
| [`cookie update`](#cookie-update) | Replace this binary with the newest stable or nightly release |
| [`cookie sessions`](#cookie-sessions) | Print a session's tool groups and skills |
| [`cookie mcp`](#cookie-mcp) | List MCP servers and authorize a remote one |

`cookie --help`, and `--help` after any subcommand, prints clap's usage;
`cookie --version` prints the version, the channel (`stable`, `nightly`, or
`source`), and for a release the commit it was built from, as in
`cookie 0.4.0-alpha.1793047587 (nightly, 67b3d8132)`.

### Global options

| Option | Meaning |
|---|---|
| `--error-details` | Accepted by every command. When the daemon refuses a request, also print the technical detail of its error, such as the upstream cause or a path (see [Errors](../reference/errors.md)). |
| `--standalone` | Plain `cookie` only: run the engine in this process, without looking for a running daemon. With a subcommand it is a usage error. |
| `--project <NAME>` | Plain `cookie` only: start a new session in this [project](../concepts/projects.md). With a subcommand it is a usage error. |

### Reaching a daemon

Every command below that takes `--url` and `--token` talks to a running
daemon; for a command with subcommands, the two may also follow the nested
subcommand. They resolve the daemon this way:

- **URL:** `--url`, else `[server] url` in this machine's `config.toml`, else
  the local daemon that table describes, `ws://<host>:<port>/ws`. The URL must
  be `ws://` or `wss://` with the path `/ws`.
- **Token:** `--token`, else the `COOKIE_DAEMON_TOKEN` environment variable,
  else `[server] token`. With none of them the command fails with
  `no daemon token`. `runtime serve --daemon` instead takes `--token`, else
  `COOKIE_RUNTIME_TOKEN`, else `[server] runtime_token`, else `[server]
  token` (see [Runtimes that dial in](../runtimes/dial-in.md)). cookie
  removes `COOKIE_DAEMON_TOKEN` and `COOKIE_RUNTIME_TOKEN` from its
  environment at startup, so the processes it starts do not inherit them.

When both `--url` and a token are given, `config.toml` is not read. See
[Server](../engine/server.md) for the `[server]` keys and
[Remote access](../daemon/remote-access.md) for daemons on other machines.

### Exit status

A command that succeeds exits `0`. One that fails prints `cookie: ` and the
error on standard error and exits `1`; when the error is a daemon refusal
that has technical detail, it adds that detail with `--error-details`, or a
line saying to run again with it. Command-line usage errors, such as an
unknown option or a missing argument, exit `2` with clap's message.
`cookie run` has its own [exit codes](#exit-codes).

## Command reference

### `cookie`

```text
cookie [--standalone] [--project <NAME>] [--error-details]
```

Opens the terminal UI for the current directory. Unless `--standalone` is
given, it first looks for a daemon on this machine, as
[A daemon already running](../daemon/persistent.md#a-daemon-already-running)
describes, and opens the TUI on it; otherwise it runs the engine in this
process and the TUI with it. Quitting the TUI exits `0`. See
[Terminal UI](tui.md).

With `--project <NAME>` the TUI starts on a new session in that
[project](../concepts/projects.md): it takes the project's default agent and
preset, with the agent's own default model, and, when the project's defaults
name runtimes, the daemon attaches those instead of the TUI's usual ones. An
agent that is gone or cannot run as root leaves the usual agent, and the
status line says so. A new session belongs to no project otherwise; nothing
is picked from the current directory.

### `cookie run`

```text
cookie run [OPTIONS] <PROMPT | -p PROMPT | -f PATH>
```

Runs one prompt through an engine in this process, without the TUI, and
never looks for a running daemon or downloads agents. First [set up
Cookie](../quickstart.md) or configure a model and [write your own
agent](../extend/agents.md). [Headless runs](#headless-runs) below
describes each option.

| Option | Default | Meaning |
|---|---|---|
| `PROMPT`, `-p`, `--prompt <PROMPT>` | | The prompt; `-` reads standard input. Exactly one prompt source is required. |
| `-f`, `--prompt-file <PATH>` | | Read the prompt from a file; `-` reads standard input. |
| `-a`, `--agent <AGENT>` | see [Selection and limits](#selection-and-limits) | Root-runnable agent ID. |
| `--preset <PRESET>` | | Agent preset for a new session. |
| `-m`, `--model <MODEL>` | see [Selection and limits](#selection-and-limits) | `provider/model` to run. |
| `--variant <VARIANT>` | | Named model variant, or `base` for none. |
| `--permission-mode <MODE>` | [`[approval] default_mode`](../engine/approval.md) | `auto-approve`, `auto-approve-n`, `auto-approve-y`, `ask`, or `yolo`; the underscore spellings are aliases. |
| `--allowed-tools <ACTION,...>` | | Permission actions to allow; repeatable and comma-delimited. |
| `--tool-group <SELECTOR=STATE>` | | A tool group's state in the session: `on`, `deferred`, or `off`, such as `mcp:exa=off` or `coding@labpc=deferred`; repeatable, exact (no patterns). |
| `--skill-state <NAME=STATE>` | | Whether the agent sees a skill: `on` or `off`; repeatable, exact. |
| `--skill <NAME>` | | Load a user-invocable skill before the prompt. |
| `--skill-args <TEXT>` | | Arguments of `--skill`; requires it. |
| `--max-turns <N>` | `100` | Most committed root model turns, at least 1. |
| `--timeout <SECONDS>` | `600` | Run timeout, at least 1. |
| `--resume-session <ID>` | | Continue this session instead of creating one. |
| `--data-dir <PATH>` | `~/.cookie-agent` | Session and artifact store. |
| `-o`, `--output <FORMAT>` | `text` | `text`, `json`, or `none`. |
| `--json` | | Alias for `--output json`; conflicts with `--output`. |
| `--output-file <PATH>` | | Write output to a file; not with `--output none`. |
| `--verbose` | | Progress on standard error and, in JSON mode, tool-output records. |

### `cookie daemon`

```text
cookie daemon [--port <PORT> | --listen <ADDR:PORT>] [--tls-cert <PATH> --tls-key <PATH>]
```

Serves the client protocol on `/ws`, the web page, and dial-in runtimes on
`/runtime`, for sessions of any directory; the sessions are stored for the
directory it starts in. It prints the ready line, then its address and client
protocol version, its process ID, and the web page's address, and runs
until a stop signal or a [restart](#cookie-daemon-restart).
Without a `[server] token` it writes a fresh one to `config.toml` first. See
[Persistent daemon](../daemon/persistent.md#separate-server-and-client).

| Option | Default | Meaning |
|---|---|---|
| `--port <PORT>` | `[server] port` | Loopback port to bind; `0` lets the OS pick one, which the ready line reports. Conflicts with `--listen`. |
| `--listen <ADDR:PORT>` | `127.0.0.1`, the port above | Address and port to bind, such as `0.0.0.0:7419`, for clients and runtimes on other machines. |
| `--tls-cert <PATH>` | | PEM certificate chain to serve `wss` with; requires `--tls-key`. |
| `--tls-key <PATH>` | | PEM private key of `--tls-cert`; requires `--tls-cert`. |

See [Remote access](../daemon/remote-access.md#listening-on-other-addresses)
before listening off loopback.

#### `cookie daemon restart`

```text
cookie daemon restart [--now] [--url <URL>] [--token <TOKEN>]
```

Asks a running daemon to restart (`daemon.restart`): it relaunches its own
executable with the same arguments and environment, which applies the
configuration `cookie config status` lists as needing a restart and runs a
binary upgraded on disk. Without `--now` the daemon waits until no turn is
running in any session, turns started meanwhile included; the command prints
what it waits for and how many turns are left. It then waits for the daemon
to come back, up to a minute, and says whether its version changed.
Ctrl-C stops waiting; the restart stays scheduled. See
[Restarting the daemon](../daemon/persistent.md#restarting-the-daemon).

| Option | Meaning |
|---|---|
| `--now` | Restart at once; running turns end, and their sessions are held until resumed (see [Restart recovery](../engine/sessions.md#restart_recovery)). Also turns a restart already waiting into an immediate one. |
| `--url <URL>` | The daemon's client URL (see [Reaching a daemon](#reaching-a-daemon)). |
| `--token <TOKEN>` | The daemon's token (see [Reaching a daemon](#reaching-a-daemon)). |

```sh
cookie daemon restart --url ws://127.0.0.1:7419/ws --token <token>
```

A daemon not started by `cookie daemon`, such as an engine embedded in
another program, answers `restart_unsupported`.

#### `cookie daemon status`

```text
cookie daemon status [--url <URL>] [--token <TOKEN>]
```

Prints the daemon's state (`starting`, `ready`, `restarting`, `stopping`,
or `failed` with why) and then each task it is busy with, with its
progress, such as:

```text
starting
  Moving sessions to the new storage layout: 41 of 97 trees (0000000000000001-home)
```

A task that does not keep the daemon from serving says *(in the
background)*. It answers while the daemon starts too. See
[Starting up](../daemon/persistent.md#starting-up).

| Option | Meaning |
|---|---|
| `--url <URL>` | The daemon's client URL (see [Reaching a daemon](#reaching-a-daemon)). |
| `--token <TOKEN>` | The daemon's token (see [Reaching a daemon](#reaching-a-daemon)). |

Every other command that talks to the daemon waits for a daemon that is
still starting and prints its progress on stderr meanwhile.

### `cookie attach`

```text
cookie attach [--url <URL>] [--token <TOKEN>]
```

Opens the terminal UI on a running daemon, found as
[Reaching a daemon](#reaching-a-daemon) says. It never runs an engine of its
own: a daemon it cannot reach or use is an error. A dropped connection is
redialed, and quitting leaves the daemon running. See
[Persistent daemon](../daemon/persistent.md#separate-server-and-client).

### `cookie web`

```text
cookie web [--url <URL>] [--token <TOKEN>] [--open]
```

Prints the daemon's web page with the token in its fragment,
`http://127.0.0.1:7419/#token=<token>`: the client URL with `ws` turned into
`http` (`wss` into `https`) and the final `ws` dropped. It does not contact
the daemon. `--open` also opens the page in the system browser (`open` on
macOS, `start` on Windows, `xdg-open` elsewhere). See [Web](web.md).

### `cookie onboard`

```text
cookie onboard [--yes] [--default-model <KEY[:VARIANT]>]...
               [--small-model <KEY[:VARIANT]|FIELD>]...
               [--utility-model <KEY[:VARIANT]|FIELD>]...
               [--acp <PRESET|other>] [--acp-where <every|local>]
               [--acp-id <ID>] [--acp-command <COMMAND>]
               [--acp-env <KEY=VALUE>]... [--acp-searches-tools]
               [--acp-check]
               [--mcp <ID,...>] [--mcp-runtime <RUNTIME>]
               [--default-agent <AGENT>]
               [--page-url <URL>] [--public-url <URL>]
               [--public-listen <ADDR:PORT>]
               [--url <URL>] [--token <TOKEN>]
```

Sets up the daemon that `--url` and `--token` name, here or on another
machine, through its onboarding API; `cookie onboard` writes nothing itself.
It first asks how agents run: on **model providers** you connect (the
steps below), on an **ACP agent** with its own login (Claude Code, Codex,
Antigravity CLI, or another), or both. The daemon is set up by either.

The models path's steps, as numbered questions:

1. **Provider**: connects one, as [`cookie connect`](#cookie-connect) does,
   when none is connected; otherwise offers to connect another.
2. **Default model** (`default_model`): a numbered list of the connected
   providers' available models, grouped by provider; `/text` searches it.
   Its variant question preselects the model's default variant, else
   `medium` when the model lists one.
3. **Small model** (`small_model`, optional): the model of subagents that
   carry out work; Enter skips it. Its variant question preselects the
   model's default variant.
4. **Utility model** (`utility_model`, optional): the model of approvals and
   session titles; Enter skips it. Its variant question preselects the
   model's first listed variant, the cheapest.

Each model question builds a [fallback list](../engine/configuration.md#default-models):
after a model, it asks for the next fallback, and Enter finishes the list.
The small model's question also takes `d` for the same models as the
default model, and the utility model's `d` or `s` (the small model's).

The daemon fetches its
[official agents](../extend/agents.md#official-agents) as it finishes, when
its default agent is missing. `--default-model`, `--small-model`, and
`--utility-model` answer those questions (`provider/model`,
`provider/model:variant`, or a field asked before, such as `default_model`),
repeated for a fallback list in order; `--yes` answers the rest with their defaults
(keep what is set, skip the optional models) and refuses rather than guess a
default model or connect a provider. Without `--yes` it needs an
interactive terminal. Running it again on a set-up daemon shows the current
provider and models. See [Getting started](../quickstart.md).

The ACP path links an [ACP agent](../extend/acp-agents.md): a preset (the
daemon lists the ones its official agents carry, such as Claude Code and
Codex, with what each machine needs) or another agent's ID and command line,
and where it runs, on every machine or on the daemon's machine only. It is
declared in `config.toml` and follows the official `_acp`
[template](../extend/agents.md#templates). The agent's harness must be
installed and logged in on each machine that runs it; cookie runs no login.
For another agent it asks whether its harness
[searches its own tools](../extend/acp-agents.md#tools-on-demand), which the
Claude Code and Codex presets say they do; `--acp-searches-tools` says so
for any choice.
Then it offers to start the agent once, to check it works (`--acp-check`
without asking). With an ACP agent, the models are optional.

Then an optional **Tools** step adds MCP servers that need no login, such
as web search, documentation, and a browser, from the daemon's presets; one
that runs a program, such as Playwright, runs on `--mcp-runtime` (the
daemon's machine by default). It also offers to start new sessions with the
linked ACP agent (`[agents] default`).

`--acp`, `--acp-where`, `--acp-id`, `--acp-command`, `--acp-env`,
`--acp-searches-tools`, `--mcp`, `--mcp-runtime`, and `--default-agent`
answer those questions; `--acp-where` defaults to `local`.

Last, it asks where you will open Cookie from, so that its links work there:
**only this computer** (removes the URLs there are), **my other devices
too** (`[server] page_url`), or **other people too** (that, and a
[public address](../daemon/remote-access.md#public-share-links) for share
links and webhooks). It prints the lines that point a cloudflared or
Tailscale Funnel tunnel at the public port; it runs neither. Enter keeps
what is set.

`--page-url`, `--public-url` (`[public] url`), and `--public-listen`
(`[public] listen`) set those without the questions, and change nothing
else; `--public-url` alone keeps the port there is, else uses
`127.0.0.1:7420`. `--yes` alone changes none of them. The daemon opens each
URL itself and the command prints whether it was reached; a URL that was
not is saved all the same. A URL the daemon refuses stops the command before
anything else is set.

### `cookie connect`

```text
cookie connect [PROVIDER_ID] [--url <URL>] [--token <TOKEN>]
```

Creates or updates the daemon's durable, global connection to a managed
provider: pick the provider (or name it), confirm, choose the auth method,
then type its setup values and credentials. It needs an interactive terminal
on standard input, output, and error: credentials are never accepted as
arguments. Answering anything but `y` or `yes` to the confirmation cancels it
with an error. See [Providers](../extend/providers.md).

A provider connected by a browser sign-in, such as `chatgpt`, prints the
sign-in address instead of asking for credentials. The redirect returns to a
listener this command opens on `127.0.0.1`; when the browser runs on another
machine, paste the address it fails to load, or forward the printed port over
SSH first. See [ChatGPT](../extend/providers.md#chatgpt).

### `cookie disconnect`

```text
cookie disconnect [PROVIDER_ID] [--url <URL>] [--token <TOKEN>]
```

Removes a managed provider connection after a `[y/N]` confirmation; it needs
an interactive terminal like `connect`. Disconnecting `chatgpt` signs out and
revokes the sign-in.

### `cookie runtime serve`

```text
cookie runtime serve --stdio [--root <DIR>]...
cookie runtime serve --daemon [<URL>] [--id <RUNTIME_ID>] [--token <TOKEN>] [--root <DIR>]...
```

Serves this machine's runtime, the `coding` capability (`read`, `write`,
`edit`, `bash`, `web_fetch`), over the runtime protocol. It needs no provider
configuration. One of `--stdio` and `--daemon` is required.

| Option | Meaning |
|---|---|
| `--stdio` | Speak the runtime protocol on standard input and output, one JSON-RPC message per line, as a [`[runtimes.<id>]` template](../runtimes/templates.md) starts it. Exits when the daemon sends `runtime/shutdown` or closes standard input. |
| `--daemon [<URL>]` | Dial in to a daemon and stay connected: this client URL, or, without one, the daemon [Reaching a daemon](#reaching-a-daemon) finds. After a drop it connects again, waiting 1 second, doubling up to 30 seconds. Its machine's `[runtimes.local.mcp]` servers and `[runtimes.local.acp.agents]` come along, and it reports changed agents as its configuration changes. |
| `--id <RUNTIME_ID>` | The runtime ID to dial in as; this machine's host name, sanitized, when omitted. Not with `--stdio`. |
| `--token <TOKEN>` | The daemon's runtime token (its client token works too), for `--daemon`; also `COOKIE_RUNTIME_TOKEN`. |
| `--root <DIR>` | Limit `coding` to workspaces under this directory; repeat for several. A leading `~` is expanded; a root that is not a directory is an error. Any workspace when omitted. |

It runs until a stop signal. See
[Runtimes that dial in](../runtimes/dial-in.md).

### `cookie runtime mcp-bridge`

```text
cookie runtime mcp-bridge --socket <PATH>
```

Copies standard input to a runtime's bridge socket and the socket to
standard output: the stdio MCP server `cookie` a runtime hands the ACP agents
it hosts, through which they call cookie's tools. The runtime starts it for
each ACP session; it is not meant to be run by hand.

| Option | Meaning |
|---|---|
| `--socket <PATH>` | The bridge socket the runtime opened for the agent's session: a Unix socket, or a named pipe on Windows. |

### `cookie config`

```text
cookie config <COMMAND> [--url <URL>] [--token <TOKEN>]
```

Reads and changes the daemon's configuration documents, `config.toml` and the
agent documents, through the daemon, which applies each change live or says
what needs a restart. See
[config.toml](../engine/configuration.md#changes-while-the-daemon-runs).

#### `cookie config edit`

`cookie config edit [PATH]` opens a document in `$VISUAL`, else `$EDITOR`,
else `vi`, or on Windows `code --wait` when VS Code is on `PATH`, else
Notepad: `config.toml` by default, or `agents/<id>.md` or
`agents/<preset>/<id>.md`. A path that does not exist yet is created, an agent
document from a template. It needs an interactive terminal. Saving it
unchanged does nothing; a change the daemon refuses as invalid offers to edit
again.

#### `cookie config set`

`cookie config set <KEY> <VALUE>` sets one dotted key of `config.toml`, such
as `cookie config set loop_warning.enabled false`. The value is TOML; text
that does not parse as TOML is a string.

#### `cookie config unset`

`cookie config unset <KEY>` removes one key of `config.toml`.

#### `cookie config remove`

`cookie config remove <PATH>` removes an agent document; a preset's last one
removes the preset.

#### `cookie config reload`

`cookie config reload` re-reads the configuration files and applies them,
after editing them by hand.

#### `cookie config status`

`cookie config status` shows whether the applied configuration matches the
files, why the last reload failed, and what needs a restart.

### `cookie machine`

```text
cookie machine <COMMAND> [--url <URL>] [--token <TOKEN>]
```

Manages the machines the daemon's runtimes run on. See
[Machines](../runtimes/index.md#machines).

#### `cookie machine list`

Lists each machine with its machine IDs, pinned and connected runtimes, the
offline runtimes it remembers with when each was last seen, platform, and
memories.

#### `cookie machine rename`

`cookie machine rename <MACHINE> <NAME>` renames a machine; its memory folder
moves with it.

#### `cookie machine assign`

`cookie machine assign <RUNTIME> <MACHINE>` pins a runtime ID to a machine,
created when the name is new.

#### `cookie machine unassign`

`cookie machine unassign <RUNTIME>` removes a runtime's pin, so that it
follows the machine ID it reports.

#### `cookie machine merge`

`cookie machine merge <FROM> <INTO>` moves one machine's IDs, pins, and
memories into another and removes it.

#### `cookie machine forget`

`cookie machine forget <MACHINE>` removes a machine that has no connected
runtimes and no memories.

#### `cookie machine forget-runtime`

`cookie machine forget-runtime <RUNTIME>` forgets where an offline runtime
ran, so it is no longer listed on its machine. A pin stays.

#### `cookie machine runtime-token`

`cookie machine runtime-token` prints the daemon's runtime token, which a
[runtime that dials in](../runtimes/dial-in.md) presents instead of the
client token.

### `cookie memory`

```text
cookie memory <COMMAND> [--url <URL>] [--token <TOKEN>]
```

Manages the daemon's memories. See
[Memory](../sessions/memory.md#managing-memory).

#### `cookie memory list`

`cookie memory list [LAYER]` lists the memories of every layer, or of one:
`user`, `agent`, `machine`, or `project`. Invalid files and entries that are
not memories are listed with the reason. Under each memory, a line gives
when it was created, modified, and last read by a model, and its size
against its limit.

#### `cookie memory show`

`cookie memory show <URL>` prints a memory, such as `project://web/build`:
when it was created, modified, and last read, its size against its limit
(and whether it is over it), then its text without the `created` and
`modified` lines the daemon keeps.

#### `cookie memory edit`

`cookie memory edit <URL>` opens a memory, frontmatter included but without
the `created` and `modified` lines the daemon keeps, in
the editor `cookie config edit` uses, such as `project://web/build`; a memory
that does not exist yet is created. Text that is not a valid memory, or a
memory that changed since it was opened, offers to edit again.

#### `cookie memory rm`

`cookie memory rm <URL> [-y | --yes]` deletes a memory, asking first unless
`--yes`.

### `cookie project`

```text
cookie project <COMMAND> [--url <URL>] [--token <TOKEN>]
```

Manages the daemon's [projects](../concepts/projects.md) by name.

#### `cookie project list`

`cookie project list` prints one line per project: its emoji and name, its
sessions and memories, whether it has an `AGENTS.md`, and its defaults.

#### `cookie project create`

`cookie project create <NAME> [--emoji <EMOJI>]` creates a project with an
empty `project://<name>/overview` memory. The name is a lowercase letter or
digit, then up to 63 lowercase letters, digits, or `-`; the emoji is exactly
one emoji.

#### `cookie project rename`

`cookie project rename <OLD> <NEW>` renames a project; its memory folder moves
with it, so its memories become `project://<new>/…`.

#### `cookie project delete`

`cookie project delete <NAME> [-y | --yes]` deletes a project with its
sessions, its memories, its `AGENTS.md`, and its defaults, asking first unless
`--yes`, with the counts of sessions and memories that go. The daemon refuses
while a session of the project runs.

#### `cookie project edit`

`cookie project edit <NAME>` opens the project's `AGENTS.md` in the editor
`cookie config edit` uses; saving it empty removes the file. A project that
changed since it was opened offers to reload it and edit again.

#### `cookie project defaults`

`cookie project defaults <NAME> --from-session <SESSION_ID>` sets the
project's defaults from a session: its runtime attachments, whether it has
`global`, and its agent and agent preset.

### `cookie cron`

```text
cookie cron <COMMAND> [--url <URL>] [--token <TOKEN>]
```

Manages the daemon's cron jobs: prompts it fires on a schedule into a
session, or into a new session per fire. See
[Scheduling prompts](../sessions/scheduling.md). The daemon needs client
protocol 1.15 or later; an older one is refused with a message saying so.
Times are printed in this machine's time zone; cron expressions are the
daemon host's local time.

#### `cookie cron list`

`cookie cron list` prints two lines per job: its ID, its name (or the start
of its prompt), and why it is disabled; then its schedule read plainly (such
as `every day at 03:00`), its next fire, its target, and the outcome of its
last fire. When `[cron] enabled = false` holds on the daemon, a first line
says jobs do not fire.

#### `cookie cron show`

`cookie cron show <ID>` prints a job: its schedule and its plain reading,
target, state, next fire, runs against its limit, delivery or agent, model, and permission mode, failures in a row, who created it and when, and
the session an agent created it in; the target and that session are named
by title with their session IDs; then
its prompt, its thread prompt and threads when it has them, and its history,
newest first, with each fire's outcome, thread, and the session it went to.

#### `cookie cron create`

```text
cookie cron create --prompt <TEXT> --schedule <SCHEDULE>
                   (--session <SESSION_ID> [--delivery steer|queue]
                    | --agent <AGENT> [--model <MODEL>] [--permission-mode <MODE>] [--project <NAME>]
                      [--thread-key <FORMAT> [--delivery steer|queue]] [--thread-prompt <TEXT>]
                      [--title <TEXT> | --title-auto])
                   [--name <NAME>] [--max-runs <RUNS>] [--disabled]
```

Creates a job and prints its ID and next fire.

| Option | Meaning |
|---|---|
| `--prompt <TEXT>` | What each fire sends. |
| `--schedule <SCHEDULE>` | Five cron fields in the daemon host's local time, such as `"0 3 * * *"`, or a delay, such as `"in 20m"` (`s`, `m`, `h`, or `d`, from `1s` to `365d`), which fires once. |
| `--name <NAME>` | What lists show instead of the prompt's start. |
| `--max-runs <RUNS>` | Cron schedules only: the fires the job delivers, a whole number, 0 or less for no limit; 1 when omitted. |
| `--session <SESSION_ID>` | Fire into this session, a root or a delegated one. |
| `--delivery <MODE>` | With `--session` or `--thread-key`: `queue` (after the running turn, the default) or `steer` (into it). |
| `--agent <AGENT>` | Start a new session with this agent per fire instead. |
| `--model <MODEL>` | With `--agent`: a model key, `default_model`, `small_model`, `utility_model`, or an ACP agent's model value; the agent's own models otherwise. An effort set by an agent stays while the model does. |
| `--level <LEVEL>` | With `--agent`: how much the run sessions think, a level of the model by name, such as `low` or `high`, looked up on the model's own levels (`--model`'s, else the agent's first); an unknown name is refused with the levels listed. The model's default level when omitted. |
| `--permission-mode <MODE>` | With `--agent`: the run sessions' mode, spelled as for `cookie run`; `auto-approve-n` when omitted. |
| `--project <NAME>` | With `--agent`: the project the run sessions belong to. |
| `--thread-key <FORMAT>` | With `--agent`: a time format of each fire's local time, such as `%Y-%m-%d`; fires with the same key go into one session, which the first creates. A format without `%` is one session for every fire. |
| `--thread-prompt <TEXT>` | With `--agent`: instructions each session the job creates gets as a plain user message before its first fire, and again after each compaction. |
| `--title <TEXT>` | With `--agent`: what the sessions are called, at most 96 characters, followed by ` · ` and the thread key or the fire's time; the job's name when omitted. |
| `--title-auto` | With `--agent`: let the model name each session after its first turn instead, as it names a session you start; does nothing while `[session_title] generate_on_first_turn` is off. |
| `--disabled` | Create the job disabled. |

#### `cookie cron edit`

`cookie cron edit <ID> [OPTIONS]` changes a job; only what the options give
changes, and an edit that changes nothing says so. It takes `--prompt`,
`--schedule`, `--name` (empty removes the name), `--max-runs`, `--session`
(fire into that session instead), `--delivery`, `--agent` (start a new
session with that agent per fire, or change a new-session job's agent),
`--model` (empty removes it; the level stays and lands on the new model's
levels), `--level` (a level by name; empty is the model's default),
`--permission-mode`, `--thread-key`
(empty starts a session at every fire again), `--thread-prompt` (empty
removes it), `--title` (empty gives the sessions the job's name again), and
`--title-auto` (`--title-auto=false` to stop). A new schedule computes the next fire from now.

#### `cookie cron rm`

`cookie cron rm <ID> [-y | --yes]` deletes a job, asking first unless
`--yes`. Its run sessions stay.

#### `cookie cron enable`

`cookie cron enable <ID>` enables a job: its next fire is computed from now,
its failure count resets, and a finished job's run count starts again. A
one-shot whose time has passed needs a new `--schedule` first.

#### `cookie cron disable`

`cookie cron disable <ID>` disables a job; it keeps its history.

#### `cookie cron run`

`cookie cron run <ID>` fires a job now, as its schedule would, and prints
the fire's outcome and the session it went to. A run now counts toward
neither the job's run limit nor its failures, and fires even with
`[cron] enabled = false`.

### `cookie webhook`

```text
cookie webhook <COMMAND> [--url <URL>] [--token <TOKEN>]
```

Manages the daemon's webhooks: URLs that turn each HTTP request they
accept into a message in a session, or into new sessions. See
[Webhooks](../sessions/webhooks.md). A webhook's URL
is its path below the daemon's public address (`[public] url`, else
`[server] page_url`), else below the address this command reached the
daemon at; a line after it warns when that address is probably reachable
only privately.

#### `cookie webhook list`

`cookie webhook list` prints three lines per webhook: its ID, its name (or
`Webhook <ID>`), and why it is disabled; then its check, its target, its
request counts, and the outcome of its last event; then its URL. When
`[webhooks] enabled = false` holds on the daemon, a first line says every
URL answers 404.

#### `cookie webhook show`

`cookie webhook show <ID>` prints a webhook: its URL, target, state, check,
delivery or agent, model, project, thread key, filter, extra headers,
limits, permission mode, failures in a row, request counts, and who created
it and when; then its prompt, its thread prompt, its threads, and its
events, newest first, with each one's outcome, thread, and session.

#### `cookie webhook create`

```text
cookie webhook create (--session <SESSION_ID> [--delivery steer|queue]
                       | --agent <AGENT> [--model <MODEL>] [--permission-mode <MODE>] [--project <NAME>]
                         [--thread-key <SOURCE> [--delivery steer|queue]] [--thread-prompt <TEXT>]
                         [--title <TEXT> | --title-auto] [--max-concurrent <COUNT>])
                      [--name <NAME>] [--prompt <TEXT>] [--check <CHECK> [--secret <SECRET>]]
                      [--filter <CONDITION>]... [--show-header <NAME>]...
                      [--max-per-hour <COUNT>] [--max-failures <COUNT>] [--disabled]
```

Creates a webhook and prints its ID, its URL, and, with a check, its
signing secret, which is shown this once (`cookie webhook secret` prints it
again).

| Option | Meaning |
|---|---|
| `--name <NAME>` | What lists show instead of the ID. |
| `--prompt <TEXT>` | Instructions sent with every event. |
| `--session <SESSION_ID>` | Deliver into this session, a root or a delegated one. |
| `--delivery <MODE>` | With `--session` or `--thread-key`: `queue` (after the running turn, the default) or `steer` (into it). |
| `--agent <AGENT>` | Start new sessions with this agent instead: one per event, or one per thread. |
| `--model <MODEL>` | With `--agent`: a model key, `default_model`, `small_model`, `utility_model`, or an ACP agent's model value. An effort set by an agent stays while the model does. |
| `--level <LEVEL>` | With `--agent`: how much the sessions think, a level of the model by name, such as `low` or `high`; an unknown name is refused with the levels listed. The model's default level when omitted. |
| `--permission-mode <MODE>` | With `--agent`: the sessions' mode, spelled as for `cookie run`; `auto-approve-n` when omitted. |
| `--project <NAME>` | With `--agent`: the project the sessions belong to. |
| `--thread-key <SOURCE>` | With `--agent`: `json:/pointer` or `header:Name`; events with the same value go into one session, which the first creates. |
| `--thread-prompt <TEXT>` | With `--agent`: instructions each session gets as a plain user message before its first event, and again after each compaction. |
| `--title <TEXT>` | With `--agent`: what the sessions are called, at most 96 characters, followed by ` · ` and the thread key or the arrival time; the webhook's name when omitted. Nothing in it is read from requests. |
| `--title-auto` | With `--agent`: let the model name each session after its first turn instead; does nothing while `[session_title] generate_on_first_turn` is off. |
| `--max-concurrent <COUNT>` | With `--agent`: how many of its sessions may run at once; later events wait. 0 or less for no limit; 1 when omitted. |
| `--check <CHECK>` | A signature check: `github`, `standard` (Standard Webhooks), `bearer`, or `"hmac_sha256 header=<name> encoding=hex\|base64 prefix=<text>"`. Without one, the URL alone admits a request. |
| `--secret <SECRET>` | With `--check`: its secret; the daemon makes one when omitted. |
| `--filter <CONDITION>` | A condition every request must meet, `header:Name=a,b` or `json:/pointer=a,b`; give it once per condition. |
| `--show-header <NAME>` | A request header the model sees besides the usual ones; give it once per header. |
| `--max-per-hour <COUNT>` | Events accepted per rolling hour; 0 or less for no limit; `[webhooks] max_per_hour` when omitted. |
| `--max-failures <COUNT>` | Failures in a row that disable the webhook; 0 or less never; `[webhooks] max_consecutive_failures` when omitted. |
| `--disabled` | Create the webhook disabled. |

#### `cookie webhook edit`

`cookie webhook edit <ID> [OPTIONS]` changes a webhook; only what the
options give changes, and an edit that changes nothing says so. It takes
the options of `create` but `--project` and `--disabled`: `--name` and
`--prompt` (empty removes them), `--session` (deliver into that session
instead), `--agent` (start new sessions with that agent, or change it),
`--delivery`, `--model` (empty removes it), `--level` (a level by name;
empty is the model's default), `--permission-mode`,
`--thread-key` (empty makes every event start a session again),
`--thread-prompt` (empty removes it), `--title` (empty gives the sessions
the webhook's name again), `--title-auto` (`--title-auto=false` to stop),
`--max-concurrent`, `--check` (empty
removes the check), `--secret` (a new secret for the check), `--filter`
(replaces the whole filter; `--no-filter` removes it), `--show-header`
(replaces the extra headers; `--no-show-headers` removes them),
`--max-per-hour`, and `--max-failures` (empty for the daemon's default).

#### `cookie webhook rm`

`cookie webhook rm <ID> [-y | --yes]` deletes a webhook, asking first unless
`--yes`. Its sessions stay.

#### `cookie webhook enable`

`cookie webhook enable <ID>` enables a webhook and resets its failure count.

#### `cookie webhook disable`

`cookie webhook disable <ID>` disables a webhook: its URL answers 404 until
it is enabled again. It keeps its history and threads.

#### `cookie webhook rotate`

`cookie webhook rotate <ID> url|secret` gives a webhook a new URL, and the
old one stops working, or a new signing secret, printed once; senders need
it before their next request.

#### `cookie webhook secret`

`cookie webhook secret <ID>` prints a webhook's signing secret.

#### `cookie webhook test`

```text
cookie webhook test <ID> [--body <FILE>] [--content-type <TYPE>] [--header "<Name>: <value>"]...
```

Delivers a test event as if a request had arrived, skipping the check, the
filter, and the limits; it counts toward neither the hourly limit nor the
failures. `--body` reads the body from a file, or from standard input for
`-`; `--content-type` names its type, such as `application/json`; each
`--header` adds a request header.

### `cookie forward`

```text
cookie forward <COMMAND> [--url <URL>] [--token <TOKEN>]
```

Lists, makes, shares, and deletes the daemon's
[forwards](../sessions/forwards.md): a machine's web app served at the
daemon's address, and TCP or UDP ports of one machine carried to another.
It connects to the daemon as [`cookie share`](#cookie-share) does. An
endpoint is `<machine>:<port>`, or `<machine>:<host>:<port>` for a host other
than `127.0.0.1`; the machine is a name `cookie machine list` prints.

#### `cookie forward list`

Prints one line per forward: its handle, kind, title, route, status, where it
is reached, when it ends, and its connections and bytes.

#### `cookie forward http`

```text
cookie forward http <TARGET> [--title <TITLE>] [--expires 1h|24h|7d|never]
```

Serves the web app at `<TARGET>`, reached from its machine, at the daemon's
address below `/p/<handle>/`, and prints the forward with its URL. The app
shares the web page's origin and can read its token, so forward only apps you
trust. `--expires` is `24h` when omitted.

#### `cookie forward tcp`

```text
cookie forward tcp <FROM> <TO> [--title <TITLE>] [--expires 1h|24h|7d|never]
```

Listens on `<FROM>` and carries each connection to `<TO>`, reached from its
machine. Port 0 in `<FROM>` picks a free port, which `cookie forward list`
then shows. A bind address other than `127.0.0.1` opens the port to that
machine's network.

#### `cookie forward udp`

```text
cookie forward udp <FROM> <TO> [--title <TITLE>] [--expires 1h|24h|7d|never]
```

As `tcp`, for UDP datagrams.

#### `cookie forward expires`

```text
cookie forward expires <FORWARD> 1h|24h|7d|never
```

Gives the forward `<FORWARD>`, a handle such as `fw_3f9a1c2e`, a new expiry
counted from now.

#### `cookie forward share`

```text
cookie forward share <FORWARD> [--expires 1d|7d|30d|never]
```

Makes a public link to the web forward `<FORWARD>` and prints it. Anyone with
the link reaches the app, whether or not it has a login of its own, until the
link or the forward ends. `--expires` is `7d` when omitted;
`cookie share revoke` revokes the link.

#### `cookie forward delete`

```text
cookie forward delete <FORWARD>
```

Stops and deletes the forward. Its connections close and its share links end.

### `cookie share`

```text
cookie share <COMMAND> [--url <URL>] [--token <TOKEN>]
```

Lists, makes, and revokes the daemon's [share links](../sessions/sharing.md):
public URLs for assets and conversations, which anyone can open without a
token. It finds the daemon as in [Reaching a daemon](#reaching-a-daemon). A link the daemon
has no `[public] url` or `[server] page_url` for is printed on the address of
the daemon's web page.

#### `cookie share list`

Prints one line per live link: its ID, title, expiry, views, and address, or
for a conversation its ID, session title, label, whether it can send, expiry,
how many guests are connected, and address.

#### `cookie share create`

```text
cookie share create <ASSET> [--session <SESSION_ID> | --project <PROJECT_ID>] [--expires 1d|7d|30d|never] [--new]
```

Makes a link to the asset `<ASSET>`, a handle such as `asset_3f9a1c2e` or its
UUID, and prints it. Without `--session` or `--project`, the handle is looked
up in every store, and a handle more than one store holds asks for one of
them. `--expires` is `7d` when omitted. An asset that already has a live link
prints that link, unless `--new` makes another.

#### `cookie share session`

```text
cookie share session <SESSION_ID> [--label <NAME>] [--watch-only] [--expires 1d|7d|30d|never]
```

Makes a link that lets whoever opens it use the root session `<SESSION_ID>` as
a guest, and prints it: its tools, machines, and approvals, on your provider
account. `--label` names who it is for, shown on the messages sent through it.
`--watch-only` lets its guests read and not act. `--expires` is `7d` when
omitted.

#### `cookie share revoke`

```text
cookie share revoke <ID> | --all
```

Revokes one link, or with `--all` every link. A revoked link stops working
at once.

### `cookie skills`

```text
cookie skills <COMMAND> [--url <URL>] [--token <TOKEN>]
```

Lists the daemon's skills and refreshes its official skills, the ones it
keeps up to date in `official_skills/` of its data root; see
[Official skills](../extend/skills.md#official-skills).

#### `cookie skills list`

`cookie skills list` prints the daemon's own skills, its user and official
ones (project skills belong to a session's workspaces): each skill's name,
where it comes from (`user`, or `official` with its version), marked
`(shadowed)` when another skill of the same name wins, and its file.

#### `cookie skills update`

`cookie skills update` refreshes the official skills now, as the daemon does
at start and daily, and prints what changed and the skills it keeps. A
refresh that fails keeps the skills it had and fails with the reason; with
`[skills] official = false` it does nothing.

#### `cookie skills check`

```text
cookie skills check <DIR> [--docs <DIR>]
```

Checks skills before they are published, with no daemon: each
`<DIR>/<name>/SKILL.md` (or `<DIR>/SKILL.md` alone) must parse, every
backticked `cookie …` command it names must exist in this build, and every
link to `https://cookie-agent.github.io/doc/latest/…` must name a page. Links
are fetched from the published site, or checked against a `docs/site`
checkout with `--docs`. An `index.json` in `<DIR>` must list every skill
there, with a version, a `requires_cookie` range, and each file's SHA-256.
Each problem is printed with its file, and any problem fails the command.

### `cookie agents`

```text
cookie agents <COMMAND> [--url <URL>] [--token <TOKEN>]
```

Lists the daemon's agents and refreshes its official agents, the ones it
keeps up to date in `official_agents/` of its data root; see
[Official agents](../extend/agents.md#official-agents).

#### `cookie agents list`

`cookie agents list` prints every agent of the daemon: its name (with its
preset, `<preset>/<id>`), its mode, and where it comes from (`user` for a
document in `agents/`, `official` with its version, `acp` for an agent a
runtime offers), marked `(default)` for the
[default agent](../extend/agents.md#the-default-agent) and `(disabled)` when
it is.

#### `cookie agents update`

`cookie agents update` refreshes the official agents now, as the daemon does
at start and daily, and prints what changed and the agents and templates
(such as `_acp`) it keeps. A
refresh that fails keeps the agents it had and fails with the reason; with
`[agents] official = false` it does nothing.

#### `cookie agents customize`

```text
cookie agents customize <ID> [--preset <PRESET>]
```

Writes `agents/<ID>.md` (or the preset's) inheriting the official agent, or
the `_acp` template for an ACP agent, with the inherited keys as comments,
and prints its path for [`cookie config edit`](#cookie-config); an existing
document is left as it is. `<ID>` may name a template as `_<name>`. This
and the commands below do what the clients' agents panel does, through the
daemon.

#### `cookie agents disable`

```text
cookie agents disable <ID> [--preset <PRESET>]
```

Writes `enabled: false` into your document of the agent, starting one that
inherits the official agent when you have none.

#### `cookie agents enable`

```text
cookie agents enable <ID> [--preset <PRESET>]
```

Removes `enabled: false` from your document, and the document with it when
nothing but `inherit` is left.

#### `cookie agents reset`

```text
cookie agents reset <ID> [--preset <PRESET>]
```

Deletes your document of the agent, so the official one (or the template)
applies again.

#### `cookie agents replace`

```text
cookie agents replace <ID> [--preset <PRESET>]
```

Copies the official document whole into yours, where refreshes no longer
change it.

#### `cookie agents check`

```text
cookie agents check <DIR>
```

Checks agent documents before they are published, with no daemon: each
`<DIR>/<id>.md` (`README.md` aside) must load with this build's strict
parser as an official agent, which holds its whole prompt and never uses
`{{default_prompt}}`, and each template `<DIR>/_<name>.md` as an official
template. An `index.json` in `<DIR>` must list every document there (agents
under `agents`, templates under `templates` by `<name>`), with a version, a
`requires_cookie` range, and its SHA-256, and every preset it carries
(`acp_presets`, `mcp_presets`) must be one this build takes: an ACP preset
with a command, an MCP preset with `where` of `global` or `machine` and a
server table the configuration reads. Each problem is printed with its
file, and any problem fails the command.

### `cookie update`

```text
cookie update [--check] [--channel stable|nightly] [--version <TAG>] [--force]
```

Replaces the running `cookie` binary with the newest release on the channel
it was installed from: a stable release updates to the newest stable, a
nightly to the newest nightly. `cookie upgrade` is the same command.

| Option | Meaning |
|---|---|
| `--check` | Print whether an update is available, and change nothing |
| `--channel stable\|nightly` | Follow this channel instead, switching to it |
| `--version <TAG>` | Install exactly this release, such as `v0.3.0`, older ones included |
| `--force` | Reinstall the newest release even when it is the installed one |

It downloads the release archive for this platform from GitHub next to the
binary, checks its SHA-256, and runs the new binary's `--version` before it
moves it over the old one, so a failed update leaves the installed binary as
it was. A binary in a directory you cannot write to needs the same rights
to update as to install (for example `sudo cookie update`). A build from
source refuses to update without `--channel` or `--version`. Set
`COOKIE_AGENT_GITHUB_TOKEN` to a GitHub token if GitHub's rate limit for
anonymous requests refuses the lookup.

The daemon is never restarted. When the local daemon runs another version,
`cookie update` says so; run [`cookie daemon restart`](#cookie-daemon-restart)
when nothing you care about is running. Runtimes on other machines run their
own binary: run `cookie update` there too. See
[Updating](../install.md#updating).

### `cookie sessions`

```text
cookie sessions <COMMAND> [--url <URL>] [--token <TOKEN>]
```

Asks a daemon about a session.

| Option | Default | Meaning |
|---|---|---|
| `--url <URL>` | `[server] url`, else the local daemon | The daemon's client URL. |
| `--token <TOKEN>` | `[server] token` | The daemon's bearer token (`COOKIE_DAEMON_TOKEN`). |

#### `cookie sessions tools`

```text
cookie sessions tools <SESSION_ID>
```

Asks a daemon (`session.tools.get`) for a session's tool groups and skills
and prints them tab-separated: each group's selector, state (`on`,
`deferred`, `off`, or `hidden by permissions`), who set it (`default`,
`agent`, `project`, or `session`), tool count, and token estimate; then each
skill's name, state, and who set it. See
[Tool groups and skills](../sessions/index.md#tool-groups-and-skills).

### `cookie mcp`

```text
cookie mcp <COMMAND> [--url <URL>] [--token <TOKEN>]
```

#### `cookie mcp list`

Lists every runtime's MCP servers, one per line: the name, its tool count,
its state, and the runtime (with its workspace) that hosts it.

#### `cookie mcp auth`

`cookie mcp auth <SERVER>` authorizes a remote MCP server of the `global`
runtime that needs OAuth. It prints the authorization URL and waits for the
browser to return to a callback on this machine's loopback; when the browser
runs on another machine, paste the URL it was redirected to. A stop signal
cancels the authorization. See [MCP](../extend/mcp.md).

## Headless runs

`cookie run` executes one prompt in this process, without the TUI or a daemon.
It is intended for CI and scripts. Its options are in
[`cookie run`](#cookie-run); this section says how a run behaves.

### Prompt input

Provide exactly one prompt source:

```console
cookie run "Review this workspace"
cookie run -p "Review this workspace"
cookie run -f request.txt
printf '%s\n' 'Review this workspace' | cookie run -
printf '%s\n' 'Review this workspace' | cookie run -p -
```

`-` reads standard input for any of them.

### Selection and limits

A new run takes `[agents] default`. If unset, it tries `primary`, then the
first agent that can start a session in the selected preset. A resumed run
keeps its previous agent if available. `--agent` takes precedence. If a
configured default cannot run, `cookie run` stops rather than silently
switching to an agent with different permissions.

The default model is the agent's first live fallback, including a
valid variant; if none is live, the first available model and its default
variant are used. Select an agent preset with `--preset`; override the effective
selection with `-a/--agent`, `-m/--model`, and `--variant`. Use `--variant base`
to select no named variant. Every override is checked before a session
starts. An [ACP agent](../extend/acp-agents.md)
chooses its own model and needs no provider: `-a codex` runs it as it is, and
`--model` or `--variant` with it is refused (name its model in its agent
document's `models`).

`--resume-session <id>` continues an existing session and defaults to its
creation preset. Supplying `--preset` selects a different preset for that run
without rewriting the session's creation selection. See
[Agent presets](../extend/agents.md#agent-presets) for resolution and persistence details.
Reaching the `--max-turns` or `--timeout` guard cancels the run and waits for
it to end.
A stop signal (`SIGINT`, `SIGTERM`, or `SIGHUP`; on Windows Ctrl-C,
Ctrl-Break, a closed console, logoff, or shutdown) follows the same
cancellation path.

### Permissions

`--permission-mode` accepts `auto-approve` (`auto_approve`), `auto-approve-n`
(`auto_approve_n`), `auto-approve-y` (`auto_approve_y`), `ask`, or `yolo`.
The selected mode applies to the whole runtime session tree, including delegated
descendants.
Headless runs never wait for approval input. In `auto-approve-n`, a reviewer
escalation is rejected and cancels the root run with exit code `3`. In
`auto-approve-y`, an escalation is approved once and the run continues
automatically, except a call whose review failed, which escalates. Other escalations anywhere in the session tree are rejected;
the runner cancels the root run and waits for the matching terminal event.
A question an [ACP agent](../extend/acp-agents.md#questions-from-the-agent)
asks anywhere in the tree is declined, with the reason "a headless `cookie
run` has no one to answer", and the run goes on.

`--allowed-tools` may be repeated or comma-delimited and accepts any
permission action, such as `read`, `write`, `bash`, `web_fetch`, `subagent`, or
`mcp` (a lowercase letter, then lowercase letters, digits, or `_`, at most 32
bytes) — each entry adds an `allow` overlay rule (resource `*`). It does
not deny omitted actions. The rule
replaces only the agent's rule with the same pattern: `--allowed-tools bash`
turns the agent's `bash: ask` into `allow`, but a narrower agent rule such as
`subagent: {reviewer: ask}` still decides the calls it matches (see
[How the levels combine](../concepts/permissions.md#how-the-levels-combine)).

### Tool groups

`--tool-group 'mcp:exa=off'` and `--skill-state 'deploy=off'` set the
session's own choices before the prompt runs: a new session's, or with
`--resume-session` the resumed one's, on top of what it chose before. Each
names one group or skill exactly. See
[Tool groups and skills](../sessions/index.md#tool-groups-and-skills).

### Skills

`--skill <name>` loads a user-invocable skill before the prompt run.
`--skill-args <text>` supplies its raw arguments and requires `--skill`. Skills
take no permission: the user may run any user-invocable skill, even one that
is off for the agent.

### Output

Select `text`, `json`, or `none` with `-o/--output`.

Text mode writes only the terminal `final_text` to standard output, and
nothing for a silent reply (`<no_reply/>`),
whose JSON `summary` says `"silent": true`. It does not
stream model deltas. With `--verbose`, ANSI-free progress lines are written to
standard error, including one for each finished tool call: `cookie run: tool`
and the call's title (with `(failed)`, `(cancelled)`, or `(interrupted)` when
it did not complete), then the first eight lines of its display as plain text,
indented, and a count of the rest. `--output none` prints the same lines. Failures and model fallback diagnostics are written to standard
error regardless of verbosity, including recovered failures in a successful run.

JSON mode writes JSON Lines. Records use these stable `type` tags:

- `event`: one accepted, ordered event for the active run.
- `tool_output`: a retained or live tool-output delta, emitted with `--verbose`.
- `tool_output_gap`: a tool-output retention or delivery gap, emitted with
  `--verbose`.
- `summary`: the final record, containing terminal status and exit code, IDs,
   turn/rejection/recovery counts, cancellation cause, final text, error detail, and the
  session usage and estimated-cost rollup.

`--output none` suppresses command output. Diagnostics and verbose progress
still use standard error.

### Failure diagnostics

`cookie run` writes failure diagnostics to stderr even with `--output none` and
without `--verbose`. JSON output retains diagnostic event fields and adds an
`error` field to the final summary (null for success). A failed tool or fallback
can produce stderr diagnostics even if the overall run subsequently succeeds.

### Exit codes

How the run ended decides the exit code. A command-line syntax error exits
with `2` before the run starts.

| Exit code | Meaning |
|---|---|
| `0` | The run completed, or a plugin hook handled the input without starting a run |
| `1` | The run failed, no model could be selected, or the runner itself failed |
| `3` | The run was cancelled because an approval was refused |
| `4` | The run was cancelled or interrupted otherwise: a stop signal, the timeout, or the turn limit |
| `5` | The environment or setup failed before the run started |
