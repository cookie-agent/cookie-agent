# Persistent daemon

Run the daemon as its own process so every client, on this machine or
another, shares its sessions. To keep it running, see
[Daemon as a service](service.md).

## Separate server and client

The daemon binds to `127.0.0.1:7419` by default:

```sh
cookie daemon
```

Its first stdout line is the machine-readable ready frame; everything the
daemon prints afterward is human logging. A supervisor writes the daemon's
stdout to a pipe and can close the pipe after reading that one line:

```text
daemon-ready {"url":"ws://127.0.0.1:7419/ws"}
```

The daemon prints it as soon as it listens, before its slower startup
work: loading the model catalog, starting the local runtime, opening the
session store (which can take a while the first time a new build moves or
converts it), and restoring memory, machines, projects, and cron jobs.
Clients connect from that line on and see what the daemon is doing; see
[Starting up](#starting-up). Once it is ready it prints
`cookie daemon ready`.

The line names no token, so the supervisor's logs hold no secret; a client
reads the token from `config.toml` (see
[Daemon authentication token](security.md#daemon-authentication-token)).
Pass `--port 0` to let the OS pick an ephemeral port; the ready line then
carries the real port, and clients must use that URL rather than guessing 7419.

Plain `cookie` in another terminal on the same machine finds it (see
[A daemon already running](#a-daemon-already-running)). `cookie attach`
requires it:

```sh
cookie attach
```

The commands that call a daemon find it in this machine's `config.toml`
(see [Command line](../clients/cli.md)); `--url` and `--token` reach a daemon
elsewhere:

```sh
cookie attach --url wss://laptop.example:7419/ws --token '<43-char base64url>'
```

A daemon on another machine listens with `--listen`; see
[Remote access](remote-access.md). The daemon also serves a web client on its
port; `cookie web` prints its address with the token (see [Web](../clients/web.md)). Unlike plain `cookie`, `cookie attach` never
falls back to an engine of its own: a daemon it cannot reach or use is an
error.

## Starting up

A daemon takes connections while it starts. A client that connects then
shows what it is doing, with progress where the daemon knows it, instead of
a connection error:

- **TUI and web client:** *Cookie is starting:* and the step, such as
  *Moving sessions to the new storage layout: 41 of 97 trees*, with a
  progress bar in the web client. Drafts stay; the composer sends once the
  daemon is ready, and the session list loads then.
- **Command line:** commands print `cookie: Cookie is starting: …` on
  stderr while they wait, then carry on. `cookie daemon status` shows the
  daemon's state and what it is busy with at any time.

If startup fails, such as on a session store a newer build laid out, the
connected clients show why, and the daemon exits as soon as they have it
(within 5 seconds). After startup, longer work the daemon does in the
background, such as a restart waiting for running turns, shows as a
one-line notice in the TUI's banner and above the web client's workspace.
Dial-in runtimes that dial while the daemon starts are told to try again
(HTTP 503) and connect once it is ready.

## A daemon already running

Plain `cookie` looks for a daemon on this machine before it starts an engine
of its own, so every client of a running daemon, `cookie daemon` as a
service included, sees the same sessions:

- It looks only when `config.toml` has `[server] token`, which
  `cookie daemon` writes at its first start. Without one it starts its own
  engine and touches no network.
- It looks at `ws://<[server] host>:<[server] port>/ws` and never at
  `[server] url`, which may name another machine: reaching another machine
  takes `cookie attach`. A daemon started with `--port` or `--listen` on
  another address, or serving only TLS, is not found.
- Nothing listening (the connection is refused, or it is not open within
  half a second) starts its own engine, silently.
- A daemon that answers within two seconds and accepts the handshake gets
  the TUI, exactly as `cookie attach` would: a dropped connection is
  retried, and quitting the TUI leaves the daemon running.
- Something that answers but cannot be used, such as a daemon refusing the
  token, a daemon of another protocol major, a TLS listener, or another
  program, starts its own engine with a notice that names the address and
  the reason.

When the daemon runs another version of cookie than this binary, the TUI
says so once; restart the daemon to upgrade it. `cookie --standalone`
always starts its own engine and never looks; it takes no subcommand.
`cookie run` never looks either: it always runs its own engine. An engine
of its own beside a running daemon opens the daemon's sessions as
read-only snapshots. A daemon running as another OS user is not told apart:
it reports the same machine, so its `local` runtime serves the directory
with that user's file permissions. Use `--standalone` or a
[runtime that dials in](../runtimes/dial-in.md) with such a
daemon.

## Stopping

The daemon, `cookie runtime serve`, and the TUI stop cleanly on a stop
signal: `SIGINT`, `SIGTERM` (`kill`, systemd), or `SIGHUP` (a closed
terminal); on Windows Ctrl-C, Ctrl-Break, a closed console, logoff, or
shutdown. The daemon stops listening and shuts down its engine and the
runtimes it started; a runtime cancels its calls and stops its MCP servers; the
TUI restores the terminal. A second signal during that shutdown exits the
daemon or runtime at once.

## Restarting the daemon

Some changes take effect only when the daemon starts: the `server`,
`plugins`, and `runtimes` parts of the configuration (`cookie config
status` lists those waiting), and a new cookie binary. Any client can
restart the daemon in place:

- **TUI:** `/restart`, or the *Restart daemon* button of the banner the TUI
  shows while a change waits for a restart.
- **Web client:** Settings → *Restart daemon*, or the same banner.
- **Command line:** `cookie daemon restart`, with `--now` to skip the wait:

  ```sh
  cookie daemon restart --url ws://127.0.0.1:7419/ws --token <token>
  ```

Each asks first: **when idle**, the default, waits until no turn is running
in any session and every [background call](../reference/tools.md#background-calls) has
reported its result; **now** interrupts the running turns and ends the
background calls without a report. The sessions whose turns it ended are
[held](../sessions/held.md) with a restart notice for their agent, and their
queued messages wait for the next turn (see
[Restart recovery](../engine/sessions.md#restart_recovery)). While a restart
waits, everything keeps working: you can send messages, queued input and
producers' messages start their turns, and cron jobs fire, and the restart
waits for those turns too. Once nothing runs, the restart is due; a turn
asked for in the moment before the daemon goes down is refused with "the
daemon is restarting", and a cron fire due then is left for the restarted
daemon, which runs it within `[cron] missed_grace`. Clients show
*Restarting when idle* and what it waits for until the connection closes,
then redial every half second for up to 30 seconds, and show the restarted
daemon's progress while it starts (see [Starting up](#starting-up)).

The daemon then shuts down as on a stop signal: it ends the runs, stops its
plugins, MCP servers, and the runtimes it started, flushes its sessions and
stores, and closes client connections saying it is restarting. Then it
starts its own executable again with the same arguments, environment, and
directory, so the restart runs the binary now on disk. It reads
`config.toml` anew. Unless you changed the settings, it keeps its token
and port, including the port chosen for `--port 0`, `--listen` with port
zero, or `[server] port = 0`. Dial-in runtimes reconnect on their own;
no session is lost.

- **Linux and macOS:** the daemon replaces itself in place (`exec`), keeping
  its process ID, so systemd and launchd see the same process and the
  ready line is printed again on the same output.
- **Windows:** the daemon starts a new process with the same command line
  and exits with status 0; the new process waits up to 30 seconds for the
  port to free. It inherits the old one's output, so the log goes on in the
  same file, but it is a new process: a scheduled task counts the old one
  as finished, and `Stop-ScheduledTask` no longer stops the daemon. Stop it
  with `cookie daemon`'s process ID, which its listening line names
  (`Stop-Process -Id <pid>`), or end the task's processes from Task
  Manager.

Only `cookie daemon` can restart itself; a daemon embedded in another
program refuses with `restart_unsupported`.
