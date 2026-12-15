# The daemon

The daemon is the gateway at the center of cookie. It owns everything that
outlives one terminal: the provider connections and the model catalog, the
sessions and their history, the agents and presets, the permission rules and
approvals, and memory. It runs the models, and it reaches the tools a session
uses through [runtimes](runtimes.md). [Clients](clients.md) only show and
steer what the daemon holds.

## In process or on its own

The same daemon runs in two ways:

- **Inside a client's process.** Plain `cookie` with no daemon around starts
  one inside the TUI's process; the bottom bar then says `standalone`.
  `cookie --standalone` always does this, and `cookie run` always runs an
  engine of its own for its one prompt. When the process ends, so does the
  daemon.
- **On its own.** `cookie daemon` serves the client protocol on a WebSocket,
  by default `ws://127.0.0.1:7419/ws`, until it is stopped. Every client that
  reaches it shares its sessions, and it can run as a service. See
  [Persistent daemon](../daemon/persistent.md).

Either way it is one engine with one store: sessions, artifacts, memory, and
the machines registry live under `~/.cookie-agent`.

## Reaching the daemon

Plain `cookie` uses a daemon already running on this machine, else starts one
in its own process; see
[A daemon already running](../daemon/persistent.md#a-daemon-already-running).
Reaching a daemon on another machine takes `cookie attach --url`; see
[Remote access](../daemon/remote-access.md).

Every connection presents the daemon's token, `[server] token` in
`config.toml`; anyone holding it is a fully trusted client. See
[Daemon authentication token](../daemon/security.md#daemon-authentication-token).

A session tree is written by one process at a time; an engine started beside
a running daemon opens the daemon's sessions as read-only snapshots. See
[Ownership](sessions.md#ownership).

## Related

- [Persistent daemon](../daemon/persistent.md) and
  [Remote access](../daemon/remote-access.md) for running it.
- [Server `[server]`](../engine/server.md) for its keys.
- [Architecture](../architecture.md#process-model) for how the engine, the
  server, and the clients are built.
