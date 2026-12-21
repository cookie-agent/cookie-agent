# Runtime Protocol Changelog

The runtime protocol's version is `MAJOR.MINOR.PATCH`
(`cookie_agent_protocol::RUNTIME_PROTOCOL_VERSION`); a minor only adds and a
major breaks (see [Version](runtime-protocol.md#version)).

## 1.26.0

- [ACP agents](runtime-protocol.md#acp-agents): `agent/start`, `agent/stop`,
  `agent/message`, `agent/exited` and `agent/mcp_open` add an optional
  `process` so one connection can carry several processes of an agent.

## 1.25.0

- The settings add `processes` ([processes](runtime-protocol.md#processes)).

## 1.24.0

- [HTTP file streaming](runtime-protocol.md#http-file-streaming): the
  negotiated `fs_http_transfer` feature, `fs/read_http` and `fs/write_http`,
  and the `fs_http_unavailable` error.

## 1.23.0

- `tool/prepare` takes `agent_md: true`, and a prepared built-in `read`,
  `edit`, or `write` may report `agent_md_candidates`, which `tool/context`
  reads ([`tool/context`](runtime-protocol.md#toolcontext)).

## 1.22.0

- `runtime/context` takes `root_only`: read only the workspace-root
  `AGENTS.md`.

## 1.21.0

- Changing files while browsing: `expect` on `fs/write_open`, `digest` on
  `fs/prepare_path`, `fs/rename`, `fs/remove`, and the `fs_conflict` and
  `fs_cross_device` errors.

## 1.20.0

- [Browsing](runtime-protocol.md#browsing): the optional `browse` and
  `filesystem` of `runtime/initialize`'s result, `fs/prepare_path`,
  `fs/list`, `fs/mkdir`, a ranged `fs/read_open`, and `modified` in
  `fs/prepare`'s result.

## 1.19.0

- [Forwards](runtime-protocol.md#forwards): the optional `net` of
  `runtime/initialize`'s result and the `net/*` messages.

## 1.18.0

- `ArtifactRef` and the `asset` display block add `folder`. Only the daemon
  makes them.

## 1.17.0

- MCP servers on demand: the `mcp_on_demand` feature, the `mcp/wanted`
  request, and the `stopped` MCP server state.

## 1.16.0

- Tool groups: `tools.groups` and each tool's optional `group`.

## 1.15.0

- The `asset` display block, shared with the client protocol. Only the
  daemon makes it.

## 1.14.0

- The shell environment's `capture` is an open enum: a value the runtime
  does not know reads as `off`.

## 1.13.0

- [Transfers](runtime-protocol.md#transfers): the optional `files` of
  `runtime/initialize`'s result and the `fs/*` requests.

## 1.12.0

- The [shell environment](runtime-protocol.md#shell-environment): the
  optional `shell_environment` of the settings,
  `runtime/shell_environment_refresh`, and `runtime/shell_environment`.

## 1.11.0

- For deferred tools, an MCP server report adds the optional `instructions`
  and a `server_tools` entry's `always_load: true`; a report's `tools` lists
  the unfiltered `server_tools` entries' published names in the same order.

## 1.10.0

- `runtime/settings_changed`: the runtime's whole new settings, applied
  without reconnecting
  ([Settings changes](runtime-protocol.md#settings-changes)). A runtime that
  dials in gets its MCP servers and ACP agents from the daemon's
  `[runtimes.<id>]`.

## 1.9.0

- An MCP server report adds the optional `server_tools`: every tool the
  server lists, by its own name and in its order, with `filtered: true` for
  one its filters left out.

## 1.8.0

- The skill source `official`.

## 1.7.0

- [ACP agents](runtime-protocol.md#acp-agents): the optional `acp_agents` of
  `runtime/initialize`'s settings and result, `runtime/agents_changed`, the
  `agent/*` relay messages, and the MCP bridge messages; the display block
  `plan`.

## 1.6.0

- An MCP server report adds the optional `filtered_tools`.

## 1.5.0

- [Runtime-scoped MCP servers](runtime-protocol.md#runtime-scoped-mcp-servers):
  an MCP server report's optional `scope`, the optional `mcp_servers` of
  `runtime/initialize`'s result, `runtime/mcp_changed`,
  `runtime/mcp_reconnect`, and a runtime's own tools, declared with
  `runtime/tools_changed`.

## 1.4.0

- `runtime/ping` ([Liveness](runtime-protocol.md#liveness)).

## 1.3.0

- The optional `home` of `runtime/initialize`'s result
  ([Home](runtime-protocol.md#home)).

## 1.2.0

- The daemon's answers to a refused dial-in are part of the protocol
  ([Dial-in refusals](runtime-protocol.md#dial-in-refusals)). No message
  changed.

## 1.1.0

- The optional `machine` of `runtime/initialize`'s result.

## 1.0.0

- The protocol froze: no `0.x` build connects to a 1.x one.

## Before 1.0.0

Versions before 0.7.0 were integers; 3 to 6 removed tool input while
running, added producer messaging, moved to one connection per runtime with
capabilities, and removed a tool result's `truncation`. 0.7.0 made the
version a semver string and moved errors to the registry's codes; 0.8.0
replaced the turn's model details with `turn.model`.
