# Protocol Reference

The daemon exposes JSON-RPC 2.0 over a WebSocket at `/ws`. This build speaks
client protocol `4.1.0`; the [changelog](protocol-changelog.md) lists what
each version changed. A client and a daemon connect when their majors are
equal: a minor only adds, so the two use what the lower minor includes, and
the patch never matters. [Compatibility](compatibility.md) states the rules
every change to the protocol follows.

## Handshake and authentication

A client must call `handshake` before any other method:

```json
{ "jsonrpc": "2.0", "id": 1, "method": "handshake", "params": {
    "protocol_version": "4.6.0",
    "client": { "kind": "web", "instance_id": "<uuid>" },
    "token": "<the daemon's token>" } }
```

The reply:

```json
{ "protocol_version": "4.6.0", "engine_version": "0.3.0",
  "origin": "client:web-<id>", "machine": "<opaque>",
  "status": { "phase": "ready" },
  "server_time": "2026-12-14T10:00:00.123Z" }
```

- **`protocol_version`** is the sender's semver version, a
  `"MAJOR.MINOR.PATCH"` string. The daemon reads it from the raw params before
  anything else: a client of another major (a `0.x` build from before the
  freeze included), or a build from before semver versions that sends an
  integer, is answered
  with `-32002` `unsupported_protocol`, whose data names both
  `supported_version` and `peer_version`. A client only sends a method or a
  member the daemon's version includes.
- **`client.kind`** names the client program: a lowercase letter followed by
  up to 15 lowercase letters, digits, or hyphens (the shipped clients use
  `tui`, `cli`, and `web`). **`client.instance_id`** is a UUID identifying one running
  client; a client keeps it across reconnects so it can recognize events it
  caused. Any number of clients may connect to one daemon at once.
- **`origin`** is `client:<kind>-<id>`, where `<id>` is the instance id as 32
  lowercase hex digits. The daemon stamps that origin on every event the
  connection's requests cause, so each client can tell its own actions from
  another client's. A repeated handshake on the same connection keeps the
  first identity.
- **`engine_version`** is the daemon's own version, for display and logs;
  **`machine`** an opaque identity of the daemon's machine when it has one,
  so a client can tell whether it runs on the same machine.
- **`status`** (since 1.65.0) is the daemon's status when it answered; see
  [Daemon status](#daemon-status). A daemon listens as soon as it has its
  configuration, before its slow startup work, and answers a client at
  once, in phase `starting` if it is not ready yet.
- **`page_url`** (since 1.67.0) is where the daemon's web page can be
  reached, its `[server] page_url`, when that is set. Clients build links
  into the page from it, such as the TUI's links to an asset, and
  otherwise from the URL they reached the daemon at (`ws` becomes `http`,
  `wss` becomes `https`, and `/ws` is dropped).
- **`page_ticket`** (since 1.80.0) opens the plugin pages the daemon serves
  at `/plugins/<name>/` ([plugin pages](../development/plugins.md#pages)).
  A web page keeps it in its `cookie_page_ticket` cookie, on the page's own
  path. It is derived from the daemon token, so rotating the token revokes
  it, and it opens plugin pages only, never `/ws` or `/runtime`.
- **`share_url`** (since 1.86.0) is the base of the daemon's share links,
  its `[public] url`, else its `[server] page_url`, when either is set
  ([Share links](#share-links)).
- **`default_permission_mode`** (since 1.100.0) is the mode a new session
  tree starts in when `session.create` names none, the daemon's
  `[approval] default_mode`. Clients show it in a new-session draft. It is
  absent while the daemon starts, from guests, and from older daemons,
  which mean `auto_approve`.
- **`server_time`** (since 4.3.0) is the daemon's clock when it answered,
  the clock that stamps every event. A client whose own clock is off
  measures the difference (against the midpoint of its request and the
  reply) and shows relative times and elapsed timers by the daemon's clock
  ([UX review follow-up](../specs/server-clock.md)).

**Authentication.** A client authenticates with the daemon's bearer token
(`[server] token`) in one of two places:

- the `Authorization: Bearer <token>` header of the WebSocket upgrade, which
  the native clients send; a wrong header is refused with HTTP 401;
- or `token` in the handshake, which a browser must use, since it cannot set
  headers on a WebSocket.

Until a connection without the header has sent the right token, the daemon
answers only `handshake`; any other request gets `-32003` `unauthenticated`.
A handshake with a wrong or missing token gets `-32003`, and the connection
closes. A connection that has not authenticated within 10 seconds is closed.
A connection that authenticated with the header but has not handshaken gets
`-32001` `handshake_required` for anything but `handshake`.

**Web origins.** `/ws` accepts an upgrade request from any web origin, or
with no `Origin` header (every native client); the token is the guard.
Dial-in runtimes on `/runtime` always authenticate with the header, and a
request there with an `Origin` header is refused with HTTP 403. Refusals there name their
reason in the response body or the close frame (see
[Dial-in refusals](runtime-protocol.md#dial-in-refusals)).

## Decoding

The daemon and its clients read what they receive by its role (see the
[compatibility spec](../specs/compatibility-v1.md) section 4):

- **Results, notifications, and the JSON-RPC envelope are information.** A
  reader ignores members it does not know, and request IDs may be integers or
  strings. Every enum in them is open: a value a newer daemon added reads as
  the fallback its type documents (for example an unknown permission effect as
  `ask`, an unknown approval status as `cancelled`), or as `unknown` for
  states a client only shows (session status, plugin state, MCP server state,
  runtime instance status, producer source status, runtime change reasons).
  An unknown `session.changed` change reads as `resync`, an unknown
  `event.subscription` message type is ignored, and an unknown
  `session.submit_input` or `session.recall_input` outcome fails that call
  with a readable error.
- **A notification a client cannot read is dropped.** The shared client
  reports it as `ClientDelivery::Diagnostic`, and no call in flight fails. A
  response it cannot read fails only its own call. A frame that is not JSON,
  or not a request, notification, or reply, ends the shared client's
  connection; the daemon instead answers such a frame with `parse_error` or
  `invalid_request` and reads on.
- **Events.** A client reads stored events with an open payload: an event of
  a type this build does not know, or one it cannot read, is delivered in its
  place as `ClientDelivery::UnknownEvent`, which advances the session's
  sequence and changes nothing else (the TUI shows a dim row in its debug
  view). A replay page does not fail for it.
- **Display blocks.** The daemon sends each connection only the display-block
  kinds its client protocol version includes: a block of a newer kind arrives
  as a `text` block of its canonical text rendering, and a block of a kind the
  daemon itself does not know (from a log a newer build wrote) is left out of
  what it sends, while the log keeps it. Every kind of this build exists from
  the first minor, so today no block is downgraded.
- **Params are commands.** An unknown or mistyped member fails with `-32602`
  and `data.code` `unknown_field` (or `unknown_variant` for a value or tag),
  with `data.field` naming the JSON path. A client sends a method or member
  only if the daemon's version includes it.

## Error diagnostics

`ModelErrorSummary.response_body` is an optional `DiagnosticText` that preserves
the supplied content, with terminal/Unicode format controls removed or replaced
and a maximum of 4,096 UTF-8 bytes, including any truncation marker. Newlines and
tabs are permitted. It is used for terminal,
fallback, and internal-agent model failures. A failed `run_finished` keeps its short `error`
and optionally includes `model_error` and `resolved_model`. Missing fields in old
events default to null and are omitted when serialized; this is an additive
event change without a protocol version bump.

## Errors

Every application error is `-32000` with a registry `data.code`, a `message`
a user can understand, and optional `data.hint` and `data.detail`; the
[error reference](errors.md) lists every code with its fields. The daemon
builds `message` and `hint` from the registry, so a code always reads the
same way, and keeps its own description of the cause (bounded and
terminal-safe, without secret-pattern redaction) as `detail`. Clients branch
only on `data.code`, show `message` and then `hint`, and show `detail` on
request; a code a client does not know reads as a generic error, whose
`message` and `hint` are already readable. `JsonRpcError` Debug formatting
redacts data. No request headers or credential dumps are added. See
[Error details](../clients/tui.md#error-details) for display and upstream limits.

## Tool-emitted messages

`PersistedToolResult` carries optional `additional_messages`, alongside its
independent display and output references. The field is an ordered array of at most four messages. Each message has role
`system` or `user` and one or more ordered `text` or `file` content parts. Empty
arrays are omitted on the wire; event validation bounds text and attachment
counts and validates every referenced artifact.

The engine materializes these messages from the persisted terminal result, so
replay and restart are deterministic. The paired tool result is placed first,
then messages are inserted in array order before the next assistant turn.
User-role messages retain their role. System-role messages are represented as
user turns whose first text part is the deterministic marker
`[tool-emitted system message; materialized as user history]`; their original
text and file parts follow in order. This translation keeps the initial system
prefix and its cache breakpoint stable because provider families disagree on
mid-history system semantics. Terminal result events use origin
`engine:tool-result`.

Elision treats a tool result and its `additional_messages` as one unit. If the
parent result is elided, none of its emitted messages enter model history and
the marker reports how many were lost. Retried or replayed termination events
replace the call record rather than applying first-attempt messages twice.
Attachments in compacted history are not recoverable from the checkpoint.

## Session mechanics

The JSON-RPC session layer lives in the `protocol_transport` crate, over the
`protocol` crate's wire types, so the server, the TUI, and the CLI share one
implementation of the protocol mechanics.

- **Transport.** `protocol::Transport` is a frame-level channel:
  `send(MessageFrame)` / `recv() -> Option<MessageFrame>`, with `MessageFrame`
  either a `Text` string or a `Value`. It carries no JSON-RPC semantics. The
  `protocol` crate provides the `InProcessStream` pair and the
  `protocol_transport` crate, behind its `websocket` feature, the client
  `WebSocketTransport`; the daemon's axum
  accept path in the `server` crate implements the same trait server-side.
- **ServerProtocol.** The server contract is one async method per RPC plus
  `connected`. The `server` crate implements it over `Engine`.
  `protocol_transport::serve`
  drives one complete session over a transport: it authenticates the
  connection (by the transport, or by the handshake's token), rejects every
  method before the handshake with `-32003` or `-32001`, correlates requests by
  id, dispatches to the implementation, and delivers notifications through a
  `ServerContext`. After the handshake, requests on one connection run
  concurrently (at most 64 in flight) and each response is written when it is
  ready, so responses can arrive out of request order. Notifications from work
  a request started, such as the live tail of `event.subscribe`, are written
  only after that request's response. A connection holds one live tail per
  session: subscribing again replaces it, and the replaced tail's queued
  notifications are written before the new tail's.
- **Client.** The client side is the concrete `protocol_transport::Client`. Its connection task correlates requests by id, demuxes
  notifications into an ordered `ClientDelivery` stream, injects cursor replays
  and gap recovery before buffered live notifications, fetches replays in pages
  of 2,000 events and delivers each replay whole once its final page arrives,
  wipes secret-bearing
  serialized frames, and fails outstanding calls on shutdown.
- **TUI and CLI.** The TUI client is a thin adapter re-exporting the server's
  `Client` wrapper; the CLI uses the same client. Both still work without the
  `tui` feature.

## Methods

Params are commands: a member a method's params schema does not list is
refused with `-32602` and `data.code` `unknown_field`, whose `field` is the
member's JSON path (`selection.model.extra`). That holds inside types session
history also stores, such as a run selection or a permission rule, which
ignore unknown members when they are read as history.

`run.start` accepts optional `reset_fallback` (default `false`). The server
normally trims a requested earlier model's suffix to the latest successfully
committed fallback in this session, matching exact model/variant identity and
agent/preset scope. Set `reset_fallback: true` for an explicit picker/model reset.
The accepted effective selection and suffix are recorded in `run_started`;
existing committed-turn events preserve progress without a new event type.
Idempotent redelivery resolves against the state preceding the original run.

| Method | Parameters | Result summary |
|---|---|---|
| `handshake` | `protocol_version`, `client` identity, optional `token` | The daemon's `protocol_version` and `engine_version`, the connection's event `origin`, and `machine` when the daemon has one (see [Handshake and authentication](#handshake-and-authentication)) |
| `catalog.get` | Empty object | The daemon's current [catalog view](#the-catalog-view) |
| `catalog.refresh` | Empty object (since 3.7.0; not available to share guests) | One outcome per source (see [Refreshing the catalog](#refreshing-the-catalog)) |
| `provider.connect` | Provider, the `expected_revision` of the catalog view, setup/auth values, client ID | Durable connection, effective auth, the new catalog view, replay state |
| `provider.disconnect` | Provider, the `expected_revision` of the catalog view, expected connection generation, client ID | Disconnect receipt (ID and time), effective auth, the new catalog view, replay state |
| `provider.auth.begin` | `provider_id`, one of its `sign_in_methods` as `method`, and `redirect_uri`: `http://127.0.0.1:<port><redirect_path>` the client catches or the user pastes back, or null for the daemon to catch it on its own machine (since 1.49.0; see [Provider sign-in](#provider-sign-in)) | `authorization_url` to open in a browser and the `redirect_uri` the sign-in uses |
| `provider.auth.complete` | `provider_id` and `callback_url`, the address the browser landed on (since 1.49.0) | The signed-in `account` (`email`, `sign_in_required`); the provider is connected and the catalog view republished |
| `provider.auth.cancel` | `provider_id` (since 1.49.0) | `provider_id`; the sign-in in progress and the daemon's listener for it end |
| `config.read` | Empty object | The documents on disk (`config.toml`, `agents/<id>.md`, `agents/<preset>/<id>.md`), each with its `text` and `fingerprint`; their `revision`; `empty_presets`; and `status` |
| `config.apply` | `expected_revision`, `changes`: `{"put": {path, text, expected_fingerprint?}}`, `{"delete": {path, expected_fingerprint}}`, `{"set": {key, value}}` (one key of `config.toml` by its path of names; `null` removes it) | The new `revision` and `status`. A refusal changes nothing and is the error `config_apply_refused`, whose `reason` is `conflict`, `invalid_configuration`, or `invalid_change` and whose `detail` says why |
| `config.reload` | Empty object | `status`: `applied_revision`, `restart_required` (`server`, `plugins`, `runtimes`), and `error` when the configuration on disk failed validation and was not applied, and `diagnostics` (since 1.18.0): what the applied configuration names that does not exist yet, such as a delegation target no agent has |
| `daemon.status` | Empty object (since 1.65.0); answered in every phase, before the daemon is ready too | The daemon's phase, tasks, and capabilities; see [Daemon status](#daemon-status) |
| `daemon.restart` | Optional `when`: `idle` (default) or `now` (since 1.19.0) | `scheduled` (whether this call scheduled the restart rather than changed one already scheduled), `active_runs`, and `background_calls` (since 1.35.0, omitted when zero); a daemon that cannot relaunch itself answers `restart_unsupported` (see [Restarting the daemon](#restarting-the-daemon)) |
| `onboarding.get` | Empty object (since 1.22.0) | Whether the daemon is set up: `ready`, `missing` (`provider`, `default_model`, and since 1.56.0 `default_agent`; an older daemon may send `small_model`), `providers_connected`, and the configured `default_model`, `small_model`, and `utility_model`, each field as configured: 1 to 32 entries of `{ model?, field?, variant? }` with exactly one of `model` and `field` (another field, `default_model`, `small_model`, or `utility_model`), absent when unset ([fallback lists](../specs/model-fallback-lists.md)). Since 1.74.0 also `paths` (`models`: `complete` and its `missing`; `acp`: `complete` and every ACP agent declaration as `{ id, runtime?, command, env_keys, description, enabled, preset?, runtimes }`), the `acp_presets` and `mcp_presets` onboarding offers, the configured `mcp_servers` (`{ name, runtime? }`), and the configured `default_agent`; while the ACP path is complete, `missing` no longer names `provider` or `default_model` ([onboarding with ACP agents](../specs/acp-onboarding.md)). Derived from the live configuration and runtime; nothing is stored, so setting up by hand counts the same |
| `acp.check` | `runtime`, `agent` (a declaration's key on that runtime) (since 1.74.0) | Starts the agent there, opens a session in the runtime's home, remembers the options it offered, and closes the session: `ok`, the `stage` reached (`declared`, `start`, `session`, `ready`), the `error`, the agent's `agent_name` and `agent_version`, and its `options` |
| `agent.documents` | Empty object (since 1.75.0) | `documents`: every agent document with where it comes from, for the agents panel: `{ id, preset?, kind, origin, inherits?, path?, official_version?, disabled? }`, `kind` an open label (`agent`, `acp`, `template`), `origin` one (`official`, `customized`, `replaced`, `own`, `follows_template`, `bare`); a template's `id` is `_<name>` ([onboarding with ACP agents](../specs/acp-onboarding.md) section 7) |
| `agent.customize` | `agent`, `preset?` (since 1.75.0) | The `path` of the user's document: written inheriting the official document (or the `_acp` template for an ACP agent) with the inherited keys as comments, or left as it is when it exists |
| `agent.set_enabled` | `agent`, `preset?`, `enabled` (since 1.75.0) | The `path`: `enabled: false` written into the user's document (started inheriting the official one when there is none), or removed, the document with it when nothing but `inherit` is left |
| `agent.reset` | `agent`, `preset?` (since 1.75.0) | The `path` of the user's document, deleted |
| `agent.replace` | `agent`, `preset?` (since 1.75.0) | The `path` of the user's document, now a copy of the official one |
| `agent.resolved` | `path` (a tree path such as `agents/primary.md` or `official_agents/_acp.md`), or `agent` and `preset?` (since 1.103.0) | An agent document after every `inherit` and `{{default_prompt}}`, for reading: `text`, `comments` (the documents' comments are kept; absent when the daemon wrote the merged frontmatter without them), `chain` (the tree paths merged, the asked-for document first), `own_document` (absent for an official document, or an ACP agent that follows its template), `keys` (`{ key, source, first_line, last_line, replaced? }`, a permission action as `permissions.<action>`, lines 1-based), `prompt?` (`{ source, first_line, last_line }`, the inherited prompt), `values` (`{ name, value }`, the model variables named, resolved). An agent `id` with no document of the user's resolves its official document, or the `_acp` template an ACP agent follows ([agent shortcuts](../specs/agent-shortcuts.md) section 4) |
| `onboarding.run` | Optional `default_model`, `small_model`, and `utility_model`, each a field's fallback list in the entries `onboarding.get` reports (a list of one is written as the entry alone, checked as `config.apply` checks it), `invalid_params` when an entry has not exactly one of `model` and `field` | The configuration `settings` set and the new `status`. Since 1.74.0 also optional `acp_agents` (each `{ id, runtime?, command, env?, description?, model?, effort?, cache_ttl?, tool_search? }`: declared under `[acp.agents.<id>]`, or the runtime's table, replacing one there, with `model` and `effort` written as an `agents/<id>.md` that inherits the `_acp` template unless that document exists), `mcp_servers` (each `{ name, runtime?, server }`, a name already taken at that place refused), and `default_agent`. When the default agent is missing, or ACP agents are added and the `_acp` template is not there, it fetches the official agents first. Refused with `onboarding_incomplete`, naming what is `missing`, when the daemon would not be set up afterwards; nothing is written then |
| `session.create` | Run selection, optional `permission_mode`, optional `permission_rules` (the initial session overlay, at most 256 rules), optional `runtimes` (`[{ runtime, capability?, workspace? }]`), optional `global` (default `true`), optional `cwd` (the client's directory), optional `project` (since 1.8.0; see [Projects](#projects)), optional `agent_options` (since 1.26.0; see [ACP agents](#acp-agents)) | Session metadata with skipped-event diagnostics, its `attachments`, and its `project`, and the session's `runtimes` |
| `session.list` | Optional cwd identity, optional `project` (a project ID, or `"none"` for sessions in no project; since 1.8.0), optional `active_since` and `before` timestamps (since 1.57.0; see [Listing recent sessions](#listing-recent-sessions)), optional `archived` (default `false`; since 4.6.0, `true` lists the archived roots instead, see [Archived sessions](#archived-sessions)) | Root session metadata list with skipped-event diagnostics, and since 1.57.0 the `older` cursor |
| `session.get` | `session` | Session metadata with skipped-event diagnostics, and the session's `runtimes`; since 4.6.0, for an archived session, `archived` (`archived_with`, the head of the archive that holds it, and `result`, its final answer) and no `runtimes` |
| `session.goal.get` | `session` | Required nullable `goal: GoalState` |
| `session.goal.set` | `session`, objective, optional `selection: RunSelection` | Activated `goal: GoalState` |
| `session.goal.lifecycle` | `session`, goal ID, expected revision, pause/resume/cancel action, optional `selection` for resume only | Updated `goal: GoalState` |
| `session.usage` | `session`, `tree?` (default false) | The `session`, its token/request rollup, cache hit rate, optional estimated cost, and per-model breakdown. With `tree`, the rollup of the whole tree the session belongs to, `session_count`, and `storage_bytes` (since 4.1.0: the bytes those sessions' files take on disk, read when asked; see [very large sessions](../specs/large-sessions.md)); a session or delegation record of the tree that is gone or damaged is `tree_usage_session_missing` or `tree_usage_delegation_corrupt` |
| `session.tree` | `session` | Recursive display snapshot; does not adopt or recover the tree |
| `session.resume` | `session` | Resumed session metadata with skipped-event diagnostics, and the session's `runtimes` |
| `session.rename` | `session`, client rename ID, set/clear/reset change | Session metadata and client ID |
| `session.project.set` | `session` (a root session), required nullable `project` | The session's metadata; it moved into the project, or out of any with `null` (see [Projects](#projects)) |
| `session.agent_option.set` | `session`, `option_id`, `value` | The session's ACP agent options after the change; `session/set_config_option` (or `session/set_mode` for an agent that offers modes but no mode option) with the agent, resuming its ACP session when it is not live (see [ACP agents](#acp-agents)) |
| `session.permission.get` | `session` | Effective permissions per action, the tree's current mode, and configured suggestions |
| `session.permission.set` | `session`, action, optional `runtime` selector (refused on `message`, as in agent documents), wildcard pattern, effect | Effective permissions after the overlay change |
| `session.permission.clear` | `session`, action, optional `runtime` selector, wildcard pattern | Effective permissions after the overlay change |
| `session.permission.suggestions.set` | `session`, `suggestions` (whole list, up to 64) | As `session.permission.get`; changes suggestions only |
| `session.permission.preview` | Run selection, optional overlay `rules` | Effective permissions a session created with them would have; creates nothing |
| `session.tools.get` | `session`; since 1.82.0 | The session's tool `groups`, one per group per runtime, and its `skills`, each with its state and the layer that decided it, and the session's own `exposure` (see [Tool groups and skills](#tool-groups-and-skills)) |
| `session.tools.set` | `session`, `exposure` (the session's choices, whole; exact selectors and skill names only); since 1.82.0 | As `session.tools.get`, afterwards |
| `runtime.groups` | `runtime`, optional `capability` and `workspace`; since 1.84.0 | What the capability brings at the workspace: its tool `groups` and project `skills`, live or as of the last time it ran (see [Tool groups and skills](#tool-groups-and-skills)) |
| `session.runtime.attach` | `session`, `runtime`, optional `capability`, `workspace` when the capability takes one | The new `attachment` and the session's `runtimes` |
| `session.runtime.detach` | `session`, attachment `name` | The session's `runtimes` |
| `runtime.list` | Empty object | Every `runtimes` entry (built-in, configured, and dial-in, with lifetime, connection, capabilities, and machine) and the opened `instances` with status (see [Runtimes](#runtimes)) |
| `session.runtime.list` | `session`; since 1.89.0 | The `runtimes` the session and its subagents attach, other than `global`, each with its lifetime, connection, platform, machine, and home; no capabilities, `message`, or activity, and `instances` empty. A guest reads this in place of `runtime.list` |
| `runtime.reconnect` | `runtime`, optional `capability`, `workspace` when the capability takes one | The `instance` afterwards, as `runtime.list` reports it |
| `runtime.connect` | `runtime` of a `spawned` runtime; since 1.55.0 | The `runtime` afterwards, as `runtime.list` reports it (see [Connecting by hand](#connecting-by-hand)) |
| `runtime.disconnect` | `runtime` of a `spawned` runtime; since 1.55.0 | The `runtime` afterwards; refused while a run or background call uses it |
| `runtime.agent.list` | `runtime`; since 1.37.0 | `agents`: the runtime's `[runtimes.<id>.acp.agents]` declarations, or for `global` (since 1.43.0) the `[acp.agents]` ones every runtime offers (see [Runtime tables](#runtime-tables)) |
| `runtime.agent.set` | `runtime`, `agent`, `definition` (`command`, `env`, `description`, `enabled`, `cache_ttl?`, and since 1.116.0 `tool_search?`: `agent` or `cookie`, [tools on demand](../extend/acp-agents.md#tools-on-demand)) | `agents` afterwards |
| `runtime.agent.delete` | `runtime`, `agent` | `agents` afterwards |
| `runtime.agent.rename` | `runtime`, `agent`, `new_agent` | `agents` afterwards, the `moved` documents, and the `stale_templates` that still name `agent` |
| `machine.list` | Empty object | Every `machines` entry, in name order (see [Machines](#machines)) |
| `machine.rename` | `machine`, new `name` | The `machines` afterwards; the machine's memory folder moves with it |
| `machine.assign` | `runtime`, `machine` | The `machines` afterwards; the runtime is pinned to the machine, created when the name is new |
| `machine.unassign` | `runtime` | The `machines` afterwards; the runtime's pin is gone |
| `machine.merge` | `from`, `into` | The `machines` afterwards; `from`'s IDs, pins, and memories moved to `into` |
| `machine.delete` | `machine` | The `machines` afterwards, without the machine |
| `machine.runtime.delete` | `runtime` | The `machines` afterwards; the daemon no longer remembers where the offline runtime ran |
| `machine.runtime_token` | none (since 1.87.0) | `token`: the daemon's `[server] runtime_token`, which a [runtime that dials in](../runtimes/dial-in.md) presents on `/runtime` instead of the client token; `null` when the daemon serves without one. `/ws` never takes it |
| `memory.list` | Optional `layer`, and at most one of `agent`, `machine`, and `project` | The `memories`, valid or not, and the `ignored` entries of the memory folder (see [Memory](#memory)) |
| `memory.read` | Memory `url` | The file's whole `text`, its `revision`, and why it is `invalid` when it is |
| `memory.write` | Memory `url`, whole-file `text`, `revision` of the file it replaces | The new `revision`, and a `notice` when an `agent://` file kept the daemon's description or keywords; without `revision` the memory must not exist |
| `memory.delete` | Memory `url`, `revision` | Empty object |
| `workspace.usage` | Required integer `days`, 1 through 30, including today (since 3.6.0; not available to share guests) | Live usage rows and collection/checkpoint status (see [Workspace usage](#workspace-usage)) |
| `project.list` | Empty object | Every `projects` entry, oldest first (see [Projects](#projects)); an older daemon sends them in name order |
| `project.get` | `project` ID | The `project` and its `agents_md` (`{ text, revision }`) when it has one |
| `project.create` | `name`, optional `emoji`, optional `defaults` | The new `project` |
| `project.update` | `project` ID, `revision`, optional `name`, `emoji` (`null` clears), `defaults` (`null` clears), `agents_md` (`""` removes) | The `project` afterwards |
| `project.delete` | `project` ID, `revision` | `deleted_sessions` and `deleted_memories` |
| `cron.list` | Empty object | Every cron job with its state and history, in creation order, and whether the daemon is `firing` (see [Cron jobs](#cron-jobs)) |
| `cron.create` | `prompt`, `schedule`, `target`, optional `title`, `max_runs`, `mode`, `permission_mode`, `max_consecutive_failures`, `enabled` | The new `job` |
| `cron.update` | `cron`, any member of `cron.create` (`null` clears `title`, `permission_mode`, `max_consecutive_failures`) | The `job` afterwards |
| `cron.delete` | `cron` | Empty object; the sessions its fires started stay |
| `cron.run` | `cron` | The `job` afterwards and the `session` the fire went to, absent when it was skipped |
| `webhook.list` | Empty object | Every webhook with its state and history, in creation order, whether the daemon is `receiving`, and the `public_base` (see [Webhooks](#webhooks)) |
| `webhook.create` | `target`, optional `title`, `prompt`, `mode`, `verify`, `filter`, `headers`, `max_per_hour`, `max_concurrent`, `permission_mode`, `max_consecutive_failures`, `enabled` | The new `webhook` and its signing `secret`, once |
| `webhook.update` | `webhook`, any member of `webhook.create` (`null` clears the optional ones) | The `webhook` afterwards, and the `secret` when the update made one |
| `webhook.delete` | `webhook` | Empty object; its sessions stay |
| `webhook.rotate` | `webhook`, `what` (`url` or `secret`) | The `webhook` afterwards, and the new `secret` for `secret` |
| `webhook.secret` | `webhook` | The `secret`, absent for a webhook without a check |
| `webhook.event` | `webhook`, `event` | The `event` with its request: `method`, `headers` but the secret ones, and `body_text` or `body_base64` |
| `webhook.test` | `webhook`, optional `body`, `content_type`, `headers` | The `webhook` afterwards and the test `event`'s ID |
| `notification.get` | Empty object | The daemon's VAPID `public_key`, whether it sends pushes (`enabled`), and the `subscriptions` it pushes to (since 1.30.0; see [Push notifications](#push-notifications)) |
| `notification.subscribe` | A browser's push subscription: `endpoint`, `p256dh`, `auth`, and a `label` | The `subscription`; the same endpoint keeps its id |
| `notification.unsubscribe` | `notification` (a subscription) | Empty object |
| `notification.test` | `notification` (a subscription) | `status` (`sent`, `gone`, or `failed`) and an optional `detail` |
| `client.presence` | `session`: the session this connection shows the user, or `null` when the user is not there | Empty object |
| `session.unread.set` | `sessions` (1 to 256 root sessions) and `unread` (since 1.51.0; see [Unread sessions](#unread-sessions)) | `changed`: the sessions whose state changed, each also announced by `session.changed`; `skipped`: the IDs it left, each with its `reason` (`session_not_found`, or `not_a_root_session` with its `root_session_id`) |
| `session.pin.set` | `sessions` (1 to 256 root sessions) and `pinned` (since 1.66.0; see [Pinned sessions](#pinned-sessions)) | `changed` and `skipped`, as `session.unread.set` answers |
| `plugin.list` | Empty object | The configured `plugins`, in hook order |
| `plugin.settings.get` | `{ name }` | A plugin's settings form and the values a client may see |
| `plugin.settings.set` | `{ name, values }` | Empty object, once the settings are stored |
| `plugin.restart` | Plugin `name` | Empty object, once the restart is under way |
| `session.permission.set_mode` | `session` (any session in the target tree), `auto_approve`/`auto_approve_n`/`auto_approve_y`/`ask`/`yolo`; updates the runtime-only tree mode | Empty object |
| `skill.list` | `session`; optional since 1.22.0, without it the daemon's own user and official skills | Discovered skills with source (`user`, `project`, or `official` since 1.22.0), precedence, visibility, permission effect, and an official skill's `version` |
| `skill.read` | `session`, skill name, arguments | Permission-checked rendered preview and descriptor |
| `skill.update` | Empty object (since 1.22.0) | Refreshes the official skills now: `enabled` (`false` with `[skills] official = false`), the `skills` kept (`name`, `version`), the ones `updated` and `removed`, and the `error` when the refresh failed and the cached ones stayed |
| `agent.update` | Empty object (since 1.56.0) | Refreshes the [official agents](../extend/agents.md#official-agents) now and reloads the configuration when they changed: `enabled` (`false` with `[agents] official = false`), the `agents` kept (`id`, `version`), the ones `updated` and `removed`, and the `error` when the refresh failed and the cached ones stayed; since 1.77.0 the official templates apart, named without their `_`: `templates` (`name`, `version`), `updated_templates`, and `removed_templates` |
| `session.compact` | `session`, required nullable focus | Whether a checkpoint was committed |
| `session.compact.cancel` | `session` | Whether a running manual compaction was cancelled |
| `session.held.resume` | `session` | `resumed`: whether the session was [held](#held-sessions); its pending producer messages then run (since 1.34.0) |
| `session.queue.dismiss` | `session`, `message` (a producer message ID) | `dismissed`: whether a waiting [restart notice](#restart-recovery) was dismissed; any other message is refused (since 3.0.0) |
| `session.queue.read` | `session`, `message` (a [queue item](#the-queue)'s `message`) | `outcome` `read` with the message's `title` and whole `content` while it waits, else `gone` (since 3.1.0) |
| `session.revert` | `session`, positive `through_seq`, `expected_last_seq` | Updated session metadata |
| `session.delete` | `session` (a root session), positive `expected_last_seq` | `deleted`: every session removed, the root first (see [Delete](#delete)) |
| `session.archive` | `session` (a root session); since 4.6.0 | `archived`: the sessions packed away, the root first; empty when it was archived already (see [Archived sessions](#archived-sessions)) |
| `session.unarchive` | `session` (any session of an archive); since 4.6.0 | `unarchived`: the sessions brought back, the archive's head first; empty when it was not archived |
| `session.fork` | `session`, positive `through_seq`, `client_fork_id` | New session ID |
| `run.start` | `session`, client run ID, selection, [`content`](#user-content) | Run ID |
| `session.select_model` | `session`, selection | Whether the session's selection changed |
| `session.submit_input` | `session`, [`content`](#user-content), `mode` (`steer` or `queue`), optional selection, client run ID, optional `reset_fallback` | `started` run ID, `steered` run ID and seq, `queued` seq, or `handled` reason |
| `session.recall_input` | `session`, seq of a pending or queued input, any client's | `recalled` content or `gone` |
| `artifact.upload.begin` | `session`, `byte_length`, optional `filename` and `kind` | `upload_id`, `chunk_bytes` (see [Media](#media)) |
| `artifact.upload.chunk` | `upload_id`, `offset`, base64 `data` of at most `chunk_bytes` bytes | Empty object |
| `artifact.upload.finish` | `upload_id`, `sha256` of every byte sent | The stored `artifact` (`ArtifactRef`), and `image` `{ width, height }` for an image |
| `artifact.upload.cancel` | `upload_id` | Empty object |
| `speech.transcribe.begin` | `byte_length`, `media_type` (an `audio/` type), optional `session` (since 1.98.0; see [Voice input](#voice-input)) | `transcription_id`, `chunk_bytes` |
| `speech.transcribe.chunk` | `transcription_id`, `offset`, base64 `data` of at most `chunk_bytes` bytes | Empty object |
| `speech.transcribe.finish` | `transcription_id`, `sha256` of every byte sent | `text`, the `backend` that answered, `duration_ms` |
| `speech.transcribe.cancel` | `transcription_id` | Empty object |
| `artifact.read` | `session`, `sha256`, optional `path` (since 1.104.0; see [Folders](#folders)), `offset`, `length` (at most 1 MiB) | Base64 `data`, `total_bytes`, `media_type` |
| `artifact.manifest` | `session`, `sha256` of a folder (since 1.104.0; see [Folders](#folders)) | The folder's `sha256`, `main`, and `entries` |
| `forward.list` | `session?` (since 1.109.0; see [Forwards](#forwards)) | `forwards`, newest first |
| `forward.create` | `kind`, `to`, `from?`, `title?`, `expires_in_hours?` (since 1.109.0) | The `forward` |
| `forward.update` | `forward` (its handle), `title?`, `expires_in_hours?` (since 1.109.0) | The `forward` |
| `forward.delete` | `forward` (since 1.109.0) | `{}` |
| `content.urls` | `targets`: up to 64 of `{ type: "artifact", session, sha256, name? }` or `{ type: "asset", store, asset }` (since 1.108.0; see [Folders](#folders)) | `urls`, one per target: `{ path, sha256, main? }` or `null` |
| `file.list` | `machine` or `runtime`, `path`, `hidden?`, `filter?`, `folders_only?`, `marks?` (since 1.112.0; see [Files](#files)) | `machine?`, `runtime`, `path`, `home?`, `parent?`, `entries`, `total`, `truncated` |
| `file.read` | `machine` or `runtime`, `path`, `offset?`, `max_bytes?` (at most 1 MiB; since 1.112.0), `digest?` (since 1.114.0) | `data` (base64), `size`, `modified?`, `media_type`, `eof`, with `digest` `sha256?` |
| `file.urls` | `machine` or `runtime`, `items`: up to 64 of `{ path, scope? }` (`file` or `folder`; since 1.112.0) | `urls`, one per item: `{ path, base?, expires_at }` or `null` |
| `file.mkdir` | `machine` or `runtime`, `path` (since 1.112.0) | `path` of the new folder |
| `file.save_asset` | `machine` or `runtime`, `session`, `path`, `scope?` (`session`, the default, or `project`), `title?` (since 1.113.0) | The `asset` |
| `file.write` | `machine` or `runtime`, `path`, `data` (base64, at most 8 MiB decoded), `expect?`: `{ sha256 }` or `{ absent: true }` (since 1.114.0) | `path`, `sha256`, `size`, `modified?` |
| `file.rename` | `machine` or `runtime`, `path`, `name` (the new name in the same folder; since 1.114.0) | `path` |
| `file.delete` | `machine` or `runtime`, `paths` (1 to 64; since 1.114.0) | `removed`, and `failed?`: `{ path, error }` |
| `file.copy` | `from`: `{ machine or runtime, paths }` (1 to 64); `to`: `{ machine or runtime, path }`, a folder (since 1.115.0) | The `op` (`FilesOp`) |
| `file.move` | As `file.copy` (since 1.115.0) | The `op` |
| `file.upload.begin` | `to`: `{ machine or runtime, path }`; `items`: `{ path, size }`, each path relative to `to` (since 1.115.0) | The `op`, and `urls`: one `PUT` address per item |
| `file.upload.chunk` | `op`, `item`, `offset`, `data` (base64, at most 1 MiB; since 1.115.0) | `{}` |
| `file.upload.finish` | `op`, `item` (since 1.115.0) | `path?`, absent for a skipped item |
| `file.op.resolve` | `op`, `choice` (`replace`, `keep_both`, `skip`), `all?` (since 1.115.0) | `{}` |
| `file.op.cancel` | `op` (since 1.115.0) | `{}` |
| `file.op.list` | (since 1.115.0) | `ops`: those running and those that ended in the last hour, newest first |
| `artifact.thumbnail` | `session`, `sha256` (since 1.105.0; see [Media](#media)) | As `asset.thumbnail`: the `sha256`, its `thumbnail?`, and without one `retry_later` |
| `attachment.delivery` | `session`, `files` (`ArtifactRef`s, at most 64), the draft's `selection` (since 1.105.0; see [Media](#media)) | Per file, in order: `sha256`, `ending` (`included`, `read_artifact`, `transfer`, `name_only`), the `label` the model gets, and `reason?` |
| `asset.list` | `store` (since 1.67.0; see [Assets](#assets)) | The store's `assets`, newest first |
| `asset.search` | `project?`, `scope?` (since 1.71.0; see [Assets](#assets)) | The `assets` of many stores, newest first, and the `sessions` whose own they list |
| `attachment.decide` | `session`, `model_turn_seq`, `content_index`, `ordinal`, `allow` (since 1.73.0; see [Attachments](#attachments)) | `{}`; the tag's next `assistant_attachment` says how it resolved |
| `attachment.save_asset` | `session`, `model_turn_seq`, `content_index`, `ordinal`, `scope?` (since 1.73.0) | The new `asset` |
| `asset.get` | `store`, `asset` ID | The `asset` as it is now, or `asset_not_found` |
| `asset.read` | `store`, `asset` ID, optional `path` (since 1.104.0; see [Folders](#folders)), `offset`, `length` (at most 1 MiB) | Base64 `data`, `total_bytes`, `media_type`, and the `sha256` of the content read |
| `asset.manifest` | `store`, `asset` ID of a folder asset (since 1.104.0; see [Folders](#folders)) | The folder's `sha256`, `main`, and `entries` |
| `asset.thumbnail` | `store`, `asset` ID (since 1.93.0; see [Assets](#assets)) | The `sha256` of the current content and its `thumbnail?`: `media_type`, base64 `data`, `width`, `height`; without one, `retry_later` (since 1.94.0) |
| `asset.rename` | `store`, `asset` ID, `title` (1 to 96 characters on one line) | The renamed `asset` |
| `asset.delete` | `store`, `asset` ID | Empty object |
| `star.status` | None (since 1.106.0; see [The star card](#the-star-card)) | `show`, and `login?`: the GitHub account the daemon stars as |
| `star.answer` | `answer`: `star`, `opened`, `later`, or `dismiss` (since 1.106.0; see [The star card](#the-star-card)) | `starred`: GitHub accepted the star |
| `share.list` | `asset?` ID, `session?` ID (since 1.88.0; see [Share links](#share-links)) | The live `shares`, newest first, `enabled`, and the live `sessions` (conversation shares, since 1.88.0) |
| `share.create` | `target` (`{ type: "asset", store, asset }`, `{ type: "session", session, label?, can_send }` of a root session, or `{ type: "forward", forward }`), `expires_in_hours` (0 or less: never), `reuse?` (refused for a session) | The `share`, tagged by `type` as its target (`asset`: a `Share`; `session`: a `SessionShare`, see [Conversation shares](#conversation-shares); `forward`: a `ForwardShare`), and `created`: false when `reuse` returned the target's newest live link |
| `share.update` | `share`, `title?` (an asset's or forward's link), `label?` and `can_send?` (a conversation share), `expires_in_hours?` (counted from now; 0 or less: never) | The changed `share`, tagged as `share.create` answers it; `share_not_found`, or `-32602` naming a member the link's kind does not have |
| `share.revoke` | `share` | Empty object, or `share_not_found` |
| `share.revoke_all` | Empty object | `revoked`, how many links |
| `run.cancel` | Run ID | `cancelled` boolean |
| `run.tool_background` | Run ID, tool call ID | `accepted` boolean: false unless the call is an executing call of a background-capable tool; it detaches at its detach point (see [Background calls](tools.md#background-calls)) |
| `session.background.list` | `session` | The session's background `calls` |
| `session.background.stop` | `session`, `job` | Empty, once the call has ended; it still reports to the model, as stopped by the user. An unknown or finished job is an error |
| `session.background.delete` | `session`, `job` (since 1.111.0) | Empty, once the ACP agent's own command `job` (`agent_task`) has left the list: cookie stops following it and holding the session, the agent's process, and a restart for it, and records it as forgotten. It ends nothing. Any other job is an error |
| `event.subscribe` | `session`, optional cursor and `cursor_timestamp`, optional `limit`; since 1.59.0 optional `view` (`full` or `display`), `from: "tail"`, and `max_bytes` | Stored events after the cursor, or `stale_cursor`; with `from: "tail"` the newest events and a `window`; the display view's `cut` results; since 1.76.0, on the first page of a paged request, `view_events`, how many events the view holds in all; starts notifications on the final page (see [Subscriptions](events.md#subscriptions)) |
| `event.page` | `session`, `before`, optional `view` and `max_bytes` (since 1.59.0) | The newest `events` before `before`, their `header`, `older_cursor`, and `cut`; no notifications (see [Newest first](events.md#newest-first)) |
| `event.read` | `session`, `seq` (since 1.59.0) | The stored `event` at `seq`, whole, or `null` |
| `event.unsubscribe` | `session` | Whether this connection had a live tail for it |
| `approval.list` | `session` (a root session), optional status | Approval records and tree grants |
| `approval.respond` | Approval identity/revision/fingerprint, client ID, decision, optional rejection feedback or `session_rule` on an eligible `approve_once` | Updated approval record |
| `elicitation.respond` | `session`, `elicitation_id`, `action` (`accept`, `decline`, or `cancel`), and `content`, the form's values by field name, for `accept` of a form | Empty object, once the answer is handed to the agent; `elicitation_not_pending` or `elicitation_answer_invalid` otherwise (see [Questions](#questions)) |
| `mcp.server.list` | Empty object | Every MCP server the daemon and its runtimes host: its `runtime_id`, `workspace`, `name`, `source`, `definition`, `state`, `tool_count`, `server_tools` (since 1.36.0), and `message` (see [MCP servers](#mcp-servers)) |
| `mcp.server.create` | `name`, `definition`, optional `runtime` (since 1.37.0) | The new server as `mcp.server.list` reports it |
| `mcp.server.update` | `name`, `definition`, optional `runtime` | The server afterwards |
| `mcp.server.delete` | `name`, optional `runtime` | `null` once the server is gone |
| `mcp.server.set_enabled` | `name`, `enabled`, optional `runtime` | The server afterwards |
| `mcp.server.rename` | `name`, `new_name`, optional `runtime`; since 1.37.0 | The server under its new name |
| `mcp.server.reconnect` | `name`, optional `runtime` and `workspace` of a server a runtime hosts | The server afterwards; a top-level server that now wants a sign-in answers with `needs_auth` rather than an error |
| `mcp.server.persist` | `name`, `target` (`user_file`) | The server afterwards, written to `config.toml` |
| `mcp.auth.begin` | `server`, the client's `redirect_uri` (loopback, or `https` since 1.11.0) | `authorization_url` to open in a browser |
| `mcp.auth.complete` | `server`, the `callback_url` the browser was redirected to | The `server` |
| `mcp.auth.cancel` | `server` | The `server` |

### User content

`run.start` and `session.submit_input` take the user's input as
`content`, a nonempty list of parts, and `session.recall_input` hands the
recalled input back the same way:

```json
"content": [
  { "type": "text", "text": "What is wrong with this layout?" },
  { "type": "file", "artifact": { "sha256": "…", "byte_length": 482113,
      "media_type": "image/png", "filename": "screenshot.png" } }
]
```

A `text` part carries text; a `file` part names an artifact of the session
tree's store by its `ArtifactRef`, as an upload returned it. The input-lane
events store the same content (see [Events](events.md)).

### Media

A client attaches a file by uploading it into the session tree's artifact
store and naming the result in a `file` part. A client that attaches before
its first prompt creates the session first; the upload publishes a session
that was still only in memory.

1. **`artifact.upload.begin`** `{ session, byte_length, filename?, kind? }`
   returns `{ upload_id, chunk_bytes }`. `kind` is `media` (the default) or,
   since 1.56.0, `file`: any file, such as an archive, a data file, or text
   over 1 MiB, which the model sees only as its label (see below). `chunk_bytes` is 1 MiB. A
   `byte_length` above the largest attachment cap (25 MiB) is refused with
   `media_too_large` whose `kind` is `file`. The upload belongs to this
   connection: another connection cannot see it, it is dropped when the
   connection closes, and a connection may have at most 8 in progress
   (`too_many_uploads`). Its bytes stream into a temporary file of the store,
   never into memory.
2. **`artifact.upload.chunk`** `{ upload_id, offset, data }` appends `data`
   (standard base64, at most `chunk_bytes` decoded bytes) at `offset`, which
   must be exactly the bytes received so far (`upload_offset_mismatch` names
   `expected_offset` otherwise; the upload waits for the right chunk). A chunk
   past `byte_length` is `upload_size_mismatch`. Requests run concurrently, so
   send a chunk once the previous one is answered.
3. **`artifact.upload.finish`** `{ upload_id, sha256 }` checks the digest
   (`digest_mismatch`), recognizes the media type from the content alone (a
   filename never decides it), validates the content as tool attachments are
   validated (structure, the 20 MiB cap or 25 MiB for video, and for images at
   most 16384 pixels a side and 16 Mi pixels), and stores the blob under its
   digest. Since 1.26.0 content that is no media file but UTF-8 without NUL
   bytes is a text file, `text/plain` of kind `text`, up to 1 MiB: an ACP
   agent may take it, a model never does. It returns `{ artifact: ArtifactRef, image? }`; put `artifact` in a
   `file` part as it is. A `file` upload skips the content checks and is
   stored as `application/octet-stream`. An upload whose digest or content is refused
   (`digest_mismatch`, `media_type_unsupported`, `media_too_large`) is
   dropped; one finished before all of its bytes arrived
   (`upload_size_mismatch`) stays in progress.
4. **`artifact.upload.cancel`** `{ upload_id }` drops an upload in progress.

An unknown or another connection's `upload_id` is `upload_not_found`.

**Leases.** A finished upload gets a one-hour temporary hold. Submitting an
input that names it adds a durable owner; a tool result or a folder in the
same tree can also own the same bytes. Expiry releases only the upload's
hold. Reverting the input releases only that input's ownership, and a fork
keeps the bytes it needs in its own tree. Restart drops the temporary holds,
not the durable owners. Cleanup can reclaim an abandoned upload after restart
without rereading the conversation.

**File labels.** Each `file` part reaches the model with its label just
before it, `[file Screenshot.jpg attached to this user message · image/jpeg
· 671 KB · artifact 0c697e90 · included below]`: its name, media type, size,
the first 8 hex digits of its digest, which `read_artifact` and `transfer`
take, and whether this request carries the file. ACP agents get the same
label before each file block. A file the request leaves out (a `file`
upload, or a file the model does not take, which a placeholder with the
reason then follows) ends `not included; read_artifact returns it`, `not
included; use transfer to copy it to a machine you work on`, or `not
included; only its name is available`, by what the request's tools can do
with it ([Media](../sessions/media.md#file-labels)).
`cookie_agent_protocol::model_text::user_file_label` renders the label.

**Admission.** `run.start` and `session.submit_input` check
every `file` part: it must name an artifact of the tree's store whose
content is what the reference says (`artifact_not_found`), and a file of a
media type the daemon recognizes (or `text/plain`) must be that media within
the daemon-wide upload limits (`media_type_unsupported`, `media_too_large`).
A refused input records nothing. Since 1.105.0 admission no longer checks a
file against the model: each request decides what its model gets
([attachments spec](../specs/attachment-handling.md) question Q2b). A file of
a kind, media type, or size the request's model does not take, a text file
for a native model (which takes none), and the parts of a kind past its
`max_count` (the latest message keeps its first ones) reach it as their
label followed by a placeholder with the reason
([Media reads](tools.md#media-reads) describes the wording); a later request
whose model takes the file sends it. A daemon before 1.105.0 refused such
an input with `media_unsupported`, `media_limit_exceeded`, or the model's
`media_too_large`; it no longer sends those for an input. An
[ACP agent](#acp-agents) gets each file its prompt capabilities take, by
kind, type, and size (its `AgentRuntime.input_media`), and the label of the
others.

**`attachment.delivery`** (since 1.105.0)
`{ session, files, selection }` answers, for each of a draft's `files`
in order, what a message of the session sent now with `selection` would give
its model or ACP agent, by the rules a request uses: `ending` `included` (the
request carries the file after its label), `read_artifact` or `transfer`
(the label alone, and that tool, offered at once or deferred, gets at it), or
`name_only` (the label alone, and no tool helps); `label`, the exact
[label](#user-content) the model gets; and `reason`, why the file is not
included (for `name_only` also why no tool helps, such as `no machine is
attached to copy it to`). An ending this build does not know reads as
`unknown`. Clients ask whenever a draft's files, its model or agent, or the
session's runtimes change; a draft of a session not yet created has nothing
to ask about and judges from the model's `input_media`.

**`artifact.read`** `{ session, sha256, offset, length }` returns
`{ data, total_bytes, media_type }`: up to `length` (at most 1 MiB) bytes
from `offset` of any artifact of the session's tree (user uploads, tool
attachments, and the `full` content of truncated display blocks), base64
encoded, fewer at the end, and none at `offset = total_bytes`. `media_type`
is recognized from the content: a media type, `text/plain` for UTF-8 text,
or `application/octet-stream`. A blob is verified against its digest when it
is first read. An artifact the store does not have is `artifact_not_found`.

**`artifact.thumbnail`** (since 1.105.0) `{ session, sha256 }` returns a
small picture of an artifact of the session's tree as `asset.thumbnail` does
for an asset ([Assets](#assets)): an image scaled down, a video's first
frame, or a PDF's first page, at most 768 pixels on its longer side, or
`retry_later` when the drawing tool was missing or slow; a
[folder](#folders) shows its main file. The daemon keeps it beside the
tree's blobs, and deletes it with its blob or the tree. The web
page shows it for a picture over 1 MiB, a video, or a PDF in the
transcript, and reads the file itself only to view it.

Model, agent, and catalog discovery uses `catalog.get`. Skills use the
session-aware `skill.list` and `skill.read` methods because visibility depends
on the governing run policy and session overlay. `session.list` returns root
sessions only: a delegated child is selected as part of its root's tree, not as
a top-level entry, and stays reachable via `session.tree`, `session.get`, and
`session.resume`.

### Voice input

Since 1.98.0 a client can dictate: it records the microphone, sends the
recording in chunks, and gets the words back to put in its composer
([voice input spec](../specs/voice-input.md)). The daemon offers it only
while its configuration has [`[speech]`](../engine/server.md#speech) backends, and
says so in the [daemon status](#daemon-status)'s `speech`, with the limits
`max_seconds` (the longest recording to make) and `max_bytes`; either is
absent when there is no limit. A client shows no microphone while `speech`
is absent.

1. **`speech.transcribe.begin`** `{ byte_length, media_type, session? }`
   returns `{ transcription_id, chunk_bytes }`. It is refused with
   `speech_unavailable` while voice input is off, `speech_too_large` above
   `max_bytes`, `speech_unsupported_media` for a type other than `audio/*`,
   and `too_many_uploads` past two recordings on the connection.
   `session` only labels the daemon's log line.
2. **`speech.transcribe.chunk`** sends the bytes as `artifact.upload.chunk`
   does, one chunk at a time.
3. **`speech.transcribe.finish`** `{ transcription_id, sha256 }` checks the
   digest, recognizes the recording (WebM or Ogg, MP4 audio, MP3, WAV, or
   FLAC; else `speech_unsupported_media`), and sends it to each backend in
   order until one answers. It returns `{ text, backend, duration_ms }`;
   `text` is empty when the backend heard no speech. When every backend
   fails, it is refused with `speech_failed`, whose `reason` lists each
   backend's failure.
4. **`speech.transcribe.cancel`** `{ transcription_id }` drops a recording,
   or abandons its transcription: the waiting `finish` is refused with
   `speech_cancelled`.

The daemon keeps no recording: each lives in its memory until `finish`
answers, `cancel` drops it, its connection closes, or it waits two minutes
for its next chunk. An unknown or another connection's `transcription_id` is
`upload_not_found`. Share guests may dictate when their link lets them send.

### Listing recent sessions

Since 1.57.0 `session.list` takes a window. With `active_since`, it returns
the root sessions last active at or after that time, and with them every
root that is unread or busy whatever its age: its tree has a run going, an
approval or a question waiting, a background call running, or a subagent
that can still wake it. Since 1.66.0 these also include every pinned root,
and every root that an enabled cron job with a next fire time targets. The answer's `older` is the cursor for what is
older, or absent once nothing is; passing it back as `before` (without
`active_since`) returns the sessions last active before it, back to the
start of the newest month that holds any, with a new `older`. So a client
lists the last few days (the TUI 30, the web page as its filter says, 7 by
default), and the TUI offers "Older", one month at a time. Both ends
together list the sessions last active from `active_since` to before
`before` (the web page's range of dates).
Without `active_since` and `before` the answer holds every root session, as
before 1.57.0, and no `older`. The daemon answers from its
[activity journals](../sessions/index.md#where-sessions-are-stored), which
are written when a session's title, project, or status changes, so a
listed `last_activity` can trail a session that is not open by its last
few events.

### Runtimes

A session uses the tools and workspace context of the
[runtime capabilities](../specs/runtime-capabilities.md) it is attached to. A
`RuntimeAttachment` is `{ name, runtime_id, capability, kind, workspace? }`:
the session-unique attachment `name` (also the tool prefix on name
collisions), the `runtime_id`, the runtime's `capability` the session uses,
the capability's `kind` (a label the runtime declares, such as `global` or
`coding`; the daemon never branches on it), and the canonical `workspace` the
runtime reported, if any. The session create, get, and resume results carry the
session's attachments in attach order; clients follow later changes through the
`runtime_attached` and `runtime_detached` events of the session. Since 1.7.0
every `SessionMeta` also carries them as `attachments`, kept current on attach
and detach, so `session.list` and `session.changed` show each session's
runtimes and workspaces without a `session.get`. Metadata an older build
wrote has none until the session records an event; a 1.6 daemon sends none.

`session.create` attaches `global` unless `global` is `false`, then each entry
of `runtimes` (`runtime`, optional `capability`, optional `workspace`) in
order; without `runtimes` it attaches `local`'s `coding` capability at `cwd`,
or at the daemon's working directory without one. `cwd` is the client's
directory as it names it. One daemon serves sessions of many directories, and
`session.list` with a `cwd_identity` shows one directory's. A session's
`cwd_identity` is decided once, when it is created, after its attachments
have opened: it is the canonical `workspace` that the first attachment with a
workspace reported, on its runtime's machine, never the client's text. So a
web client's `~/x` and a TUI's `/home/ada/x` attaching one workspace give
one identity. A session with no workspace attachment records `cwd`
canonicalized on the daemon's machine, or as given when that fails (the
daemon's working directory without `cwd`). Delegated sessions copy their
parent's, and sessions created before 1.7.0 keep the identity they stored.
An empty `runtimes` list creates a
session with no coding runtime. Instances that are not running are started
first, and a failure creates no session and records no instance. No session
is created over a runtime that is not online: a dial-in runtime that is not
connected, the one a project's defaults name included, is refused at once
with ``runtime `<id>` is not connected (last seen <time>)``, and an instance
that is already open is used only over a connection that answers (see
[Liveness](runtime-protocol.md#liveness)). `session.runtime.attach` follows
the same rules.

`session.runtime.attach` and `session.runtime.detach` are rejected while the
session has an active run (`session running`). Attach connects the runtime
and opens the capability's instance when needed, and records nothing when
that fails: neither an attachment nor, for an instance that never opened, a
`failed` instance in `runtime.list`. The error says which step failed:
``runtime `<id>` failed to start: <reason>`` when the runtime could not be
reached, and ``runtime `<id>` could not open `<capability>` for workspace
`<workspace>`: <reason>`` with the runtime's own reason when it refused the
workspace, such as one outside the directories it serves. Without `capability` it attaches the runtime's only capability;
a runtime that offers several asks for one, naming them. The attachment's
name is the name the instance reports (`global`, or
`<runtime ID>_<workspace basename>` for a `coding` instance), suffixed `_2`,
`_3`, ... when the session already has an attachment of that name; attaching
an instance a session already has is an error. A capability that takes a
workspace requires `workspace`, except `local`'s `coding`, which opens at the
daemon's working directory without one; a capability that takes none
refuses one. Besides `global` and `local`, the runtimes are the configured
[`[runtimes.<id>]`](../runtimes/templates.md) tables and the
[dial-in runtimes](../runtimes/dial-in.md) that have
connected since the daemon started; attaching any other runtime ID is an
`unknown runtime` error, and attaching a dial-in runtime that is not
connected now fails. The daemon passes `workspace`
to the runtime exactly as given; the attachment records the canonical path
the runtime reported, and two spellings of one workspace share an instance.

`runtime.list` returns each runtime as a `RuntimeListing`: its `runtime_id`;
its `lifetime` (`builtin` for `global` and `local`, `spawned` for a
template, `dial_in` for a runtime that connected on its own); whether the daemon is `connected` to it now; its `capabilities`
(`name`, `kind`, `takes_workspace`, `description`), empty until it has
connected once; its `platform`; its `machine` (see [Machines](#machines));
since 1.7.0 its `home`, the home directory it reported (runtime protocol
1.3.0, absent when it reported none), which `global` and `local` report as
the daemon's; and a `message` saying why its last attempt to connect failed, or, for a
dial-in runtime that went away, ``runtime `<id>` disconnected: <reason>``,
where a runtime that stopped cleanly gives `the other end closed the
connection`. Since 1.55.0 it also has `active_runs`, the active runs of
sessions that attach it, and `background_calls`, the background calls
executing on it (an ACP agent's commands included), each omitted when zero
and always zero for `global` and `local`; `runtime.changed` announces a
change to either. Clients store and compare paths canonical and absolute and only show them
shorter: a path of a runtime with a `home` reads `~` for the home itself and
`~/rest` under it, and a path of a runtime without one stays absolute
(`cookie_agent_client_state::paths::display_path`). Each instance has its `runtime_id`, `capability`, reported
`attachment_name`, `kind`, `workspace`, and `platform` once started, its
`status` (`starting`, `ready`, `reconnecting`, `failed`, or `stopped`), and a
failure `message`.

`runtime.reconnect` retries an instance now: a `failed` instance is started
again, under a new generation, and keeps its identity; an instance that is not
running is started; a `ready` or `reconnecting` one is left as it is.
`capability` and `workspace` follow the attach rule, and for a failed instance it is the
`workspace` that `runtime.list` reports. A start that fails is an error with
the reason, worded as for attach. An instance `runtime.list` already showed
stays `failed` with the new reason, which `runtime.changed` reports; one it
did not show stays unrecorded. Retrying `global`
also retries its failed MCP servers.

#### Connecting by hand

`runtime.connect` and `runtime.disconnect` (since 1.55.0) take a runtime
the daemon starts from a template (`lifetime: spawned`); `builtin` and
`dial_in` runtimes are refused, since they connect on their own.

- `runtime.connect` starts the runtime's process and waits for its
  `runtime/initialize`, up to its `startup_timeout_ms`, without opening an
  instance: it tries that the runtime starts. A connected runtime is left as
  it is. A start that fails is an error with the reason, and
  `runtime.list` shows it as the runtime's `message`.
- `runtime.disconnect` is refused while the runtime's `active_runs` or
  `background_calls` is not zero. Otherwise its instances become `stopped`,
  without a reconnect, and its process gets `runtime/shutdown`. Opening a
  session that attaches it (`session.resume`) leaves it down; the next
  run, attach, session creation, or delegation that needs it starts it
  again, as do `runtime.connect` and `runtime.reconnect`.
- **Per-session runtimes** (since 1.102.0): a runtime whose template gives
  each session tree its own process lists `per_session: true`, and each of
  its instances names its tree's root session as `owner`. Such a runtime
  starts only on use, so `runtime.connect` refuses it.
  `runtime.disconnect` with `session` stops that tree's process, refused
  while the tree uses it; without `session` it stops every process nothing
  uses. A `session` is refused for a shared runtime and for
  `runtime.connect`. See
  [one runtime per session tree](../runtimes/templates.md#one-runtime-per-session-tree).

### Machines

Every runtime belongs to one **machine**, the computer it runs on (see the
[memory spec](../specs/memory.md#3-machines)). The daemon keeps its machines
in a registry, `machines.json` in its data folder, which only the
`machine.*` methods change. A runtime is assigned when it connects, in this
order: the machine that pins its runtime ID; the machine that stands for the
machine ID it reported in the [runtime protocol](runtime-protocol.md#machines);
a new machine for that ID, named after the runtime's sanitized host name with
`-2`, `-3`, … added on a clash; and, for a runtime that reported no ID, a new
machine pinning it, named after its runtime ID. `global` and `local` belong to
the daemon's own machine. Machine names are a lowercase ASCII letter followed
by up to 31 lowercase letters, digits, `_`, or `-`. `runtime.list` gives each
runtime's `machine`: the one it is assigned to while connected, else the one
it is pinned to or the daemon last saw it on.

Since 1.10.0 the registry remembers where each spawned or dial-in runtime
ran: when it connects, `machines.json` records the machine ID, platform, and
home it reported, and when the daemon last saw it connect or disconnect. A
runtime that is not connected is placed by its pin, else by that record, so
it keeps its machine while it is offline and across restarts; only a runtime
that never connected has no machine. `runtime.list` gives such a runtime its
remembered `machine`, `platform`, and `home`, with `connected: false`. A
record goes with `machine.runtime.delete`, with `machine.delete` of its
machine, and, for a configured runtime, when a configuration reload or a
restart no longer has its `[runtimes.<id>]` table; a dial-in runtime's stays
until it is forgotten.

`machine.list` returns each machine as a `MachineInfo`: its `name`; the
machine `ids` it stands for; the runtime IDs `pinned` to it; the `connected`
runtimes assigned to it, each with its `runtime_id`, `assigned_by`
(`pinned` or `machine_id`), and `platform`; since 1.10.0 the `remembered`
runtimes that are not connected, each with its `runtime_id`, `assigned_by`
(`pinned` or `last_seen`), `platform`, `home`, and `last_seen` time; the
`platform` its connected runtimes agree on; and its number of `memories`, the
memory files in its memory folder.

Each change answers with the machines afterwards, moves the connected
runtimes it affects at once, and sends `machine.changed`; a session's
system prompt names the new machine from its next run. A change holds the
memory lock while it rewrites the registry and moves memory folders, and
fails, changing nothing, when it cannot:

- `machine.rename` fails with `machine_name_taken` when another machine, or
  a memory folder that belongs to none, has the name.
- `machine.assign` removes the runtime's pin from any other machine.
- `machine.unassign` of a runtime no machine pins is `runtime_not_pinned`.
- `machine.merge` fails with `machine_memory_conflict` when both memory
  folders hold a file of one name, and with `machine_merge_self` for one
  machine.
- `machine.delete` fails with `machine_in_use` while a connected runtime
  belongs to the machine or its memory folder holds anything. Remembered
  runtimes do not keep it; their records go with it.
- `machine.runtime.delete` fails with `runtime_still_connected` while the
  runtime is connected, and with `runtime_not_remembered` when the registry
  keeps no record of it. A pin stays.

An unknown machine is `machine_not_found`; a registry or folder that cannot
be read or written is `machine_store_failed`.

### Memory

The daemon's memory is Markdown files with `description` and `keywords`
frontmatter, in four layers, each file addressed by a memory URL:
`user://<category>`, `agent://<agent>`, `machine://<machine>/<name>`, and
`project://<project>/<name>` (see the [memory guide](../sessions/memory.md)
and the [memory spec](../specs/memory.md#5-memory-urls)). The `memory.*`
methods act on the files for the user, with no session; a change never
refreshes the memory snapshot of an open session, which a later run takes
when it would anyway.

`memory.list` returns each file as a `MemoryInfo`: its `url`, `layer`
(`user`, `agent`, `machine`, or `project`), `group` (the machine or project
of a `machine://` or `project://` memory), `revision`, `size` in bytes, and
either its `description` and `keywords` or the reason it is `invalid`. An
`agent://` file whose agent the agent registry no longer has is
`orphaned`. `ignored` lists, by path in the memory folder, what is not a
memory file of the layout (a file without `.md`, a name that breaks the
naming rules, something nested too deep) with the reason. `layer` keeps one
layer; `agent`, `machine`, or `project` keeps one agent's file, one
machine's memories, or one project's, and only one of the three may be
given. A filter that contradicts `layer` or another filter is `-32602`.

A **revision** is the first 16 hex digits of the SHA-256 of the file's
bytes. `memory.write` takes the whole file text, frontmatter included, and
checks it like the model's `memory_write`: it must parse, follow the file
format, and fit its kind's `[memory]` limit (a memory already over it may
only shrink; otherwise `memory_refused`). Without `revision` it creates the
memory, and fails with `memory_exists` when it exists; with `revision` it
replaces the memory at that revision, and fails with
`memory_revision_mismatch` when the file changed since, or
`memory_not_found` when it is gone. Both errors carry the file's current
`revision`. `memory.delete` needs the revision as well. Unlike the model,
the user may create and delete `user://` categories and delete `agent://`
files; an `agent://` file is created only for an agent the agent registry
has (`memory_refused`).

The daemon keeps an `agent://` file for every agent that is not internal
and owns its `description` and two keywords, the agent ID and its mode (see
the [memory guide](../sessions/memory.md#agent-memory)). A `memory.write` of
such a file keeps them: when the text gives another description or leaves a
daemon keyword out, the daemon puts its own frontmatter in place, keeps the
body and any other keywords, and says what it kept in the result's `notice`
(since 1.6.0). A file whose agent the registry no longer has keeps the
description it has.

A URL that is not a memory URL is `memory_url_invalid`; text that is not a
valid memory is `memory_invalid` with the reason; a malformed `revision` is
`-32602`. Another process holding the memory lock is `memory_busy`, and a
file that cannot be read or written is `memory_store_failed`. Each change
sends `memory.changed` to every connection; changes another daemon sharing
the data folder makes are not announced.

A `project://` URL must name a project that exists: a write to another is
`memory_refused`, naming the projects there are (since 1.8.0). Every project
has `project://<name>/overview`, whose description the daemon owns, kept by a
write and reported in its `notice` like an agent file's.

### Workspace usage

Since 3.6.0, `workspace.usage` reports work observed across the daemon, not
what remains in session history after a revert or fork. It is available to
full-access clients only while [Daemon status](#daemon-status) advertises
`workspace_usage: true`. The request requires `days`, an integer from 1
through 30, counting the current UTC day.

- `today` is the daemon's UTC date (`YYYY-MM-DD`); `collection_started_at`
  is the timestamp when collection began. Earlier usage is not backfilled.
- `snapshots_enabled` says whether the collector writes snapshots.
  `checkpointed_at`, when present, is the timestamp of the last successful
  disk checkpoint. The rows include live usage, even after that checkpoint.
  `snapshot_error`, when present, describes a snapshot issue without
  preventing live reporting.
- Each `rows` entry aggregates a UTC `day` (`YYYY-MM-DD`), `project` (if
  assigned at the time of the work), `agent`, and `model` (if known).
  Dates without observations need not have a row.
- `totals` counts `completions` and those with `token_reports`. Its cost
  counts are `priced` (estimated or reported, including zero), `unpriced`
  (token usage but no price), and `not_reported` (neither). The known cost
  subtotals are `estimated_cost_usd` and `reported_cost_usd`.
- The optional token sums are `input_tokens`, `output_tokens`,
  `fresh_input_tokens`, `cache_read_tokens`, `cache_write_tokens`, and
  `reasoning_tokens`. Token and cost sums are absent when no applicable
  value was observed and may be partial. Cache splits can already be part
  of input; reasoning can already be part of output.
- `cache_rate_read_tokens` and `cache_rate_input_tokens` are the numerator
  and denominator from completions with comparable counts. Add each across
  rows before dividing; a zero denominator means no rate is available.

### Projects

Since 1.8.0 the daemon keeps projects: named bodies of work a session may
belong to (see [Projects](../concepts/projects.md) and the
[projects spec](../specs/projects.md)). `project.list` returns each project
as a `ProjectInfo`: its opaque `id`, which sessions refer to it by; its
`name`, which follows the memory name rule and is the name of its memory
folder; an optional `emoji`; its `revision`; its `defaults`; whether it
`has_agents_md`; and the counts of its root `sessions` and its `memories`.

`defaults` is `{ preset?, agent?, global, runtimes, exposure? }`: `global` and
`runtimes` (`[{ runtime_id, capability?, workspace? }]`) have the shape of
`session.create`'s members of the same names; `agent` and `preset` name an
agent and its preset as a `RunSelection` does; `exposure` (since 1.82.0) is
a `ToolExposure`, the tool group and skill choices a new session copies,
exact selectors and skill names only (see
[Tool groups and skills](#tool-groups-and-skills)). `project.create` and
`project.update` check them like `session.create`'s `runtimes`, except that
the runtimes need not be connected, and refuse an agent the daemon does not
list in that preset, or one that cannot run as root (`project_invalid`). An
`emoji` is exactly one emoji: one extended grapheme cluster of at most 32
bytes that Unicode marks as an emoji, not ASCII, whitespace, or a control
character.

A project's **revision** is the first 16 hex digits of the SHA-256 of its
`project.toml` and its `AGENTS.md`; `project.update` and `project.delete`
send the revision last read, and a project changed since is
`project_changed` with its current `revision`. `project.get` returns the
`AGENTS.md` text with the revision of the file alone. A name another project
has is `project_name_taken`; an unknown ID is `project_not_found`.

- **Sessions.** `session.create` with `project` records it with the
  creation (`session_project_set`); an unknown ID is `project_not_found`,
  checked before anything is attached. When the creation omits `runtimes`
  and the project's defaults name runtimes or leave out `global`, the
  session attaches the defaults' `global` and `runtimes`; an explicit
  `runtimes`, even an empty one, wins. When the creation carries no
  `exposure`, the session starts with a copy of the defaults' `exposure`,
  each rule marked `from_project`. The daemon never applies the default
  `agent` and `preset`: the creation's selection is the client's to set.
- **Membership.** `SessionMeta.project` is the project a session belongs to:
  a root's own, a delegated session's root's. A session whose project no
  longer exists has none. `session.project.set` moves a root session, also
  while it runs, which takes effect at its next run; a delegated session is
  `project_root_session_only`. Moving announces `session.changed`
  `upserted`, and never changes the session's attachments or agent.
- **Rename.** `project.update` with `name` moves the memory folder under the
  memory lock before it rewrites the project; when the move fails nothing
  changes. Old `project://<old>/…` URLs no longer resolve.
- **Delete.** `project.delete` is `project_sessions_running`, naming the
  root sessions in `session_ids`, while any session tree of the project is
  busy. Otherwise it deletes every session tree of the project as
  `session.delete` does (each announced as `removed`), then the project's
  whole memory folder, non-memory files included, then the project with
  its assets, and returns the counts (`deleted_assets` since 1.67.0).

Each change sends `project.changed` to every connection. A failure to read
or write a project is `project_store_failed`.

### Attachments

Since 1.73.0 an agent attaches files in its reply with `<attach …/>` tags
([spec](../specs/message-attachments.md)): `src` (a path, with `machine`),
`artifact` (a hex SHA-256 of the session tree's artifacts), or `asset` (a
handle), and an optional `title`. Only a tag in the reply's Markdown text
counts, never one in code; `cookie_agent_protocol::attach_tags` is the one
reading every client shares. The engine resolves each tag once its turn is
committed and records the event `assistant_attachment { model_turn_seq,
content_index, ordinal, tag, outcome }`: the `ordinal`th tag of text part
`content_index`. `outcome` is `pending_approval`, `attached { file }` (a
`PersistedFilePart` of the tree's artifacts), `shown { asset }` (an
`AssetBlock`, which clients show as the asset is now), or `failed { reason
}`. A tag's later event replaces its earlier one. `attachment.decide`
answers one waiting for the user; `attachment.save_asset` makes an asset
of an attached file. The event is skippable: a reader that does not know
it shows the tag as text.

### Assets

Since 1.67.0 agents give the user files as **assets**
([spec](../specs/assets.md)): the `assets` tools write and show them, and
clients list, read, rename, and delete them. Each asset is kept in one
**store**, a tagged `AssetStore`:

| `type` | Fields | Holds |
|---|---|---|
| `session` | `session`: the tree's root | One session tree's own assets, deleted with the tree |
| `project` | `project` | A project's assets |
| `shared` | none | The assets of every session in no project |

An `Asset` has its `id`, its `handle` (`asset_` and 8 hex digits, which the
model names it by), its `store`, `title`, `media_type`, `byte_length`, the
`sha256` of its current content, the `filename` it was last written from,
and `created` and `updated` stamps (`at`, `session`, `agent`). Writing an
asset again replaces its content and changes its `sha256`; there are no
versions. `asset.read` reads the current content a chunk at a time, and
says which content each chunk came from in `sha256`: a read whose `sha256`
differs from the one before it started over on new content.

Since 1.93.0 `asset.thumbnail` returns a small picture of the current
content, so a list of assets need not read them: a JPEG, or a PNG for a
picture with transparent pixels, whose longer side is at most 768 pixels.
The daemon draws PNG, JPEG, GIF, and WebP pictures itself, a video's first
frame with `ffmpeg`, and a PDF's first page with `pdftoppm`, when each is on
its `PATH`, and keeps the result with the content until the content goes.
Other kinds, and content that does not decode, have no `thumbnail`. Since
1.94.0 `retry_later` says, when there is none, that asking again later may
give one: the tool was missing or too slow, or the content went while it
was read. A thumbnail is named by its content, so a client may keep it, and
a `false` `retry_later`, by `sha256` for good.

A figure in a tool result is an `asset` display block: its `store`, the
`asset` ID, and the `handle`, `title`, `media_type`, `byte_length`, and
`filename` the asset had when it was shown. Clients show the asset as
`asset.get` returns it now, and those fields when it is gone. Its tool call
has the presentation hint `figure`. A store the request names that does not
exist, or a session store named by a session that is not a root, is
`-32602`; an asset the store does not hold is `asset_not_found`. Each change
sends `asset.changed` to every connection.

Since 1.71.0 `asset.search` lists many stores at once, as the web's
Assets tab does. `project` is a tagged `AssetProjectFilter`, `{ "type":
"project", "project": … }` or `{ "type": "no_project" }` (sessions in no
project and the shared store), every project's and no project's when
absent; a session tree's own assets go by its root's project. `scope` is
`session` or `project`, both when absent. The result's `sessions` names
each tree whose own assets it lists: its root `session`, `title`, and
`project`. A project the daemon does not have is `-32602`.


### Folders

Since 1.104.0 an attachment or an asset may be a **folder** with a main
file ([spec](../specs/folder-artifacts.md)). A folder is stored as its files
and one manifest, all in the store's blobs; its digest is the manifest's.
A reference to one, an `ArtifactRef`, a file part's `PersistedFilePart`, an
`Asset`, or an `asset` display block, carries `folder` `{ main, files,
bytes }`: the main file's path, how many files the folder holds, and their
bytes together. Its `sha256` and `byte_length` are the manifest's, and its
`media_type` is the main file's, so a client that shows a reference by its
media type shows a folder as its main file.

`artifact.read` and `asset.read` take an optional `path` and read that file
of a folder, with the file's own `total_bytes` and `media_type`; without
one, a folder reads as its main file. A `path` the folder does not have, or
one given for a file, is `bad_params` with `field` `path`.
`artifact.manifest` and `asset.manifest` return the folder's `entries`,
each `{ path, sha256, byte_length, media_type }`, sorted by path; asked of a
file, they are `bad_params`.

Since 1.108.0 the daemon serves artifacts and assets over HTTP, files and
folders alike, on its `/f/` route: `content.urls` returns, for each target,
the `path` from the daemon's root (`f/<store>/<sha256>/<key>/<name>` for a
file, or a folder's base ending in `/`, whose files are below it by their
paths and whose zip is the base with `.zip` for its last `/`), the `sha256`
it names, and a folder's `main`. The key is an HMAC of the daemon token, so
a URL needs no token and holds until the content is gone or the token
changes. Answers allow any origin without credentials, HTML and SVG carry
the sandbox policy shared links' `raw` carries, and `?download` makes a
file an attachment. A web page reads a file over HTTP first and over
`artifact.read` or `asset.read` when HTTP fails. A share guest's
connection is refused the method and reads over its connection.

### Files

Since 1.112.0 the user browses a machine's files ([spec](../specs/file-browsing.md)).
Every `file.*` method is for owner connections only; a share guest is
refused them. A request names a `machine`, which the daemon serves through
a connected runtime of it that reports `browse`, or one `runtime`. A
machine whose browsing runtimes report different `filesystem` IDs (the
containers of a temporary runtime, say) is refused with
`ambiguous_machine`, naming them; name a `runtime` then. `machine.list`
gives each connected runtime's `browse` and `filesystem`. A path is
absolute or starts with `~`, the runtime's home. No permission rule
applies: the user acts.

- **`file.list`** lists one folder: folders and links to folders first,
  then the rest, by name. An entry has `name`, `kind` (`file`, `folder`,
  `link`, `other`), `size?`, `modified?` (RFC 3339), and for a link
  `target?` and `target_kind?`; with `marks`, a folder's `marks` (`git`,
  `agents`). At most 5000 entries come back; `truncated` says more matched
  `filter`, and `total` counts them all.
- **`file.read`** reads up to 1 MiB of a file from `offset`, with the
  whole file's `size` and its `media_type`, told from its first bytes, then
  its extension.
- **`file.urls`** makes HTTP addresses on the daemon's `/m/` route, which
  serves a file read live from the runtime, `GET` and `HEAD` with ranges,
  `?download` as an attachment. A URL names its runtime, an expiry 12 hours
  away (`expires_at`), and a key: an HMAC of the daemon token over the
  runtime, the expiry, and the path's first segments, which no request
  can climb out of. A `file` URL reaches that file; a `folder` one (for an
  HTML page) every file below its folder, whose URL comes as `base` for
  the page's `<base>`, except a page in the home or at `/`, which gets
  `file`. Answers allow any origin without credentials, are not cached
  (`private, no-store`, with `Last-Modified`), and carry the sandbox
  policy of `/f/`; every failure is the same 404. The route is not on the
  public listener.
- **`file.mkdir`** makes one folder, whose parent exists, for the
  workspace picker's *New folder*.
- **`file.save_asset`** (since 1.113.0) saves a file, or a folder with
  everything below it, as an asset of `session`'s tree (or of its project
  with `scope: project`), titled after the file unless `title` says.
- **`file.write`** (since 1.114.0) writes a whole file of at most
  8 MiB, put in place once it has arrived; a replaced file keeps its mode.
  `expect` is checked just before: `sha256` (what `file.read` with
  `digest` reported) says the file must still hold that content, and
  `absent` that nothing may be at the path, for a new file. A mismatch
  answers `fs_conflict` with the `sha256` and `modified` of what is there
  now. Without `expect` the file is replaced whatever it holds.
- **`file.rename`** (since 1.114.0) gives a file or folder a new `name`
  in its folder; a name that is taken answers `fs_conflict`.
- **`file.delete`** (since 1.114.0) removes each path permanently, a
  folder with everything below it and a link without what it leads to;
  what it could not remove is in `failed`, naming the first path that
  stayed. Clients ask before they send it.
- **Changing** needs a runtime of runtime protocol 1.21.0; an older one
  answers `files_unavailable`. The daemon log has a line for every change.
- **Operations** (since 1.115.0) take time and run in the daemon:
  `file.copy` and `file.move` put each source into the `to` folder under
  its own name, and `file.upload.begin` the client's files under their
  relative paths. Within one runtime a copy is the runtime's own copy and a
  move a rename; between runtimes, or a move across devices, the daemon
  relays the bytes as `transfer` does, checking each item's SHA-256, and a
  move removes its source only once the copy is in place. A `FilesOp` has
  `op` (`fop_` and 12 hex digits), `kind` (`copy`, `move`, `upload`),
  `state` (`running`, `conflict`, `done`, `failed`, `cancelled`), `from?`
  and `to` (`machine?`, `runtime`, `path`), `items_total`, `items_done`,
  `bytes_total?`, `bytes_done`, `current?`, `conflict?`, `failures`
  (`item`, `error`), `skipped`, `started_at`, and `ended_at?`. Every owner
  connection gets **`file.op.changed`** with the whole `FilesOp` on each
  change of state and at most four times a second as bytes move.
- **Conflicts:** an item whose name is taken in the destination pauses
  the operation in `conflict`, naming the item, the `path` there, and its
  `kind`, until `file.op.resolve` answers: `replace` replaces the file or
  merges into the folder, `keep_both` names the new item `name (2).ext`,
  `skip` leaves it out; `all` answers every later conflict the same way.
  `file.op.cancel` stops an operation; what was put in place stays, and
  a partly written item is removed.
- **Uploads** send each item's bytes with `PUT` to its URL (`m/up/<op>/
  <item>/<key>` from the daemon's root, keyed with the daemon token), from
  the page's own origin: `201` with the path once it is in place, `204`
  for a skipped item, and `409` while its name is taken and nobody has
  answered; once answered, the client sends it again. Without HTTP, it
  sends `file.upload.chunk` in order and then `file.upload.finish`. An
  upload belongs to its connection and fails when that closes; a copy or
  move belongs to the daemon and outlives its connection.
- **`session`** (since 1.113.0, every `file.*` request): with `runtime`,
  a runtime that runs one process per session tree (a temporary runtime)
  is reached in that tree's process, and its `/m/` URLs name it as
  `<runtime>~<session>`.

Failures: `files_unavailable` (the machine or runtime is unknown, not
connected, or cannot browse), `ambiguous_machine`, `fs_conflict`, and
`files_failed` with the system's reason.

### Forwards

Since 1.109.0 the daemon forwards ports ([spec](../specs/forwards.md)): an
`http` forward serves a machine's web app under `/p/<handle>/` on the
daemon's listener, and a `tcp` or `udp` forward listens on one machine and
connects to `to` from another, the daemon relaying every byte over the
runtimes' connections. A `Forward` has its `id`, its `handle` (`fw_` and 8
hex digits), `kind`, `to` (`machine`, `host`, `port`), for `tcp` and `udp`
`from` (`machine`, `bind`, `port`), `title?`, `owner?` (the root session
whose tree made it; none for the user's), `created`, `expires_at?` (none
for never), and its live `status` (`active`, `waiting` for a machine,
`failed` with a `reason`, or `expired`), `address` (an `http` forward's
path from the daemon's root, or the `bind:port` it listens on), counts of
open and all connections, bytes in and out, and its `recent` connections.

`forward.create` makes the user's forward, which belongs to no session and
lasts `expires_in_hours` (default 24; 0 or less never ends);
`forward.update` sets a new title or an expiry counted from now; deleting a
session tree deletes the forwards it made. `forward.changed` says to list
them again, at most once a second. A guest lists its shared session's
forwards and nothing else. Refusals are `forward_not_found` and
`forward_invalid`, with the reason in `detail`.

Since 1.110.0 the daemon serves an `http` forward's app at
`/p/<handle>/<path>` on its listener, unsandboxed and on the page's own
origin, for a request with the page ticket cookie or the token; a guest of
a conversation share reaches the shared session's forwards at
`/s/<id>/p/<handle>/`. Only headers change on the way: the path loses its
prefix, `Host` is the target's, `X-Forwarded-Prefix` and the other
`X-Forwarded-*` headers say where the app is, the page ticket cookie is
taken out, and a `Location` from the root and a cookie for the whole site
get the prefix. WebSockets are upgraded end to end. `share.create` with a
`forward` target makes a public link whose root is the app, `/s/<id>/`, for anyone with it
until it or the forward ends; `share.list` lists them in `forwards`, and
`share.revoke` revokes one. An agent shows a forward in its reply with
`<attach forward="fw_…" path="/…"/>`, whose outcome is `forwarded` with a
`ForwardBlock` (`handle`, `kind`, `title?`, `route`) and the `path`.
### Share links

Since 1.86.0 a share link is a public URL for one asset
([spec](../specs/share-links.md)): anyone who has it opens the asset's
landing page at `s/<id>` below the share base, without the token, until it
expires or is revoked. A `Share` has its `id` (22 base64url characters, the
link's secret), `path` (`s/<id>`), `url` when the daemon knows its share
base (else a client puts the address it reached the daemon's page at before
`path`), the asset's `store` and `asset` ID, the `title` the landing page
is headed with, the asset's current `media_type` and `byte_length`,
`created` (`at`, and the `session` and `agent` of an agent's call, absent
for the user's), `expires_at` (absent: never), `views`, and `last_viewed`.
A link always shows the asset as it is now.

`expires_in_hours` counts from the call; 0 or less never expires, and one
too far away to represent is `-32602`. `share.create` with `reuse` returns
the asset's or forward's newest live link instead of making one. A link whose asset is deleted is removed with it, and so are a
deleted session tree's and project's (`project.delete` also returns
`deleted_shares`). While `[share] enabled` is false, `share.create` is
`shares_disabled` and every link answers as gone; `share.list` says so in
`enabled`. Each change but a view sends `share.changed` to every
connection.

### The star card

Since 1.106.0 the daemon decides when the web page asks for a GitHub star
([spec](../specs/github-star.md)). `star.status` answers `show: true` once
the daemon has been used for 7 days (from `first_used` in
`<data_root>/star.json`), unless an answer ended the card or **Later**
hid it within the last 7 days. With a GitHub token on its machine
(`GH_TOKEN`, `GITHUB_TOKEN`, or `gh auth token`) the daemon also names the
account in `login`, and when that account has starred the repository it
records so and answers `show: false`. It reaches GitHub only once the card
would otherwise show, and keeps what GitHub said for 24 hours.

`star.answer` records the user's answer: `star` stars as `login`, and
`starred` says whether GitHub accepted; `opened` says the page opened the
repository's page; `later` hides the card for 7 days; `dismiss` ends it.
`star` and `opened` end it too, whatever the outcome. An answer after the
card ended changes nothing, and an answer the daemon does not know is
`-32602`. Each change sends `star.changed` to every connection. Guests get
neither method nor the notification.


### Conversation shares

Since 1.88.0 a conversation share is a share link that opens a root session
for whoever has it ([spec](../specs/conversation-shares.md)). A `SessionShare`
has its `id`, `path`, and `url?` as a `Share`, then `session`, the session's
`title?`, the `label` messages sent through it show, `can_send`, `created`,
`expires_at?`, `views` (guest connections), `last_viewed?`, and `connected`.

A guest connects to `s/<id>/ws` below the share base, with no token and from
any `Origin`, and speaks this protocol. Its hello carries `guest`
(`session`, `label`, `can_send`, `expires_at?`) and no `page_ticket`,
`page_url`, `share_url`, or `machine`. What it asks for is checked first: it
reads the session and its delegated sessions, and acts in the session when
`can_send`. Everything else answers `not_allowed_for_guest`, as does an act
that carries a `selection` or `reset_fallback`, so a guest's run uses the
session's agent and model. It gets the notifications of its tree, and none of
the daemon's others. Revoking or changing a link closes its connections.

The origin of what a guest causes is `client:guest-<label in base 32>-<8 hex
digits>`. A client shows the label on the guest's messages (`guest_label` in
`cookie_agent_protocol`); the model never sees it.

### Cron jobs

Since 1.15.0 the daemon keeps cron jobs: prompts it fires on a schedule, into
an existing session or into a new session per fire (see the
[cron spec](../specs/cron.md)). A `CronJob` is its daemon-assigned `id`
(`cron_` and eight lowercase letters and digits; since 2.0.0, before which
it had no prefix), an optional `title` (at most 96
characters; since 2.0.0, before which it was `name`), the `prompt`, the
`schedule`, `max_runs`, the `target`, `mode` for an in-session job,
`permission_mode` for a new-session job, an optional
`max_consecutive_failures`, `enabled` with a `disabled_reason` (`finished`,
`failed` with `failures`, or `disabled` `by` the user or an agent),
`created_by` (`"user"` or `{ agent: { agent, session } }`), `created_at`, and
its state: `next_fire`, `runs`, `consecutive_failures`, `last_fire`, and the
`history` of its latest fires.

- **Schedule.** `{ cron: "<minute hour day-of-month month day-of-week>" }`
  in the daemon host's local time, day of month and day of week combining
  with OR when both are restricted; `{ in: "<n>s|m|h|d" }` (1s to 365d) on
  create and update, which the daemon stores as `{ at: <time> }`; or
  `{ at: <time> }` in the future. `max_runs` is a whole number from 1 or
  `"unlimited"`, 1 when omitted, for cron schedules only; `cron.create`
  and `cron.update` also take a whole number of 0 or less for
  `"unlimited"` (1.42.0), which jobs report as `"unlimited"`. A job that reaches
  it is kept disabled as `finished` when you created it, and deleted when an
  agent did.
- **Target.** `{ root: <root session ID> }`, `{ subagent: <delegated
  session ID> }`, or `{ new: <template> }`; its kind (`TargetKind`:
  `root`, `subagent`, or `new`) is the resource of the `cron` permission. A template is `{ agent, preset?,
  model?, permission_rules?, runtimes?, global?, cwd?, project?,
  acp_runtime?, thread_key?, thread_prompt? }`, checked as `session.create`
  would check it; its agent must be able to run as a root. `mode` is
  `queue` (default) or `steer`; `permission_mode` defaults to
  `auto_approve_n`.
- **Threads** (since 1.95.0; [webhooks spec](../specs/webhooks.md) section
  8). A template's `thread_key` is a time format (`strftime`, at most 64
  characters) of each fire's scheduled time in the host's local time:
  fires whose keys match go into one session, which the first creates,
  with the job's `mode`, which such a job takes; a format without `%`
  is one session for every fire. `thread_prompt` (at most 32 KiB) is sent
  to each session the job creates as a plain user message before its first
  fire, and again before the first fire after each compaction (an ACP
  agent's session gets it once). Its `user_input_submitted` carries the
  origin `engine:cron-<job id>`, which `thread_prompt_owner` reads. The
  job lists its `threads` (`{ key, session_id, last_used }`, at most 1024,
  the most recently used last), and each fire its `thread_key`.
- **Fires.** Each `history` entry is a `CronFire`: `scheduled_at` (absent
  for a run now), `fired_at`, `run_now`, the `outcome` (`pending`,
  `delivered`, `skipped` with a `reason`, or `failed` with an `error`),
  `missed` for a fire skipped because the daemon was down, the `session_id`
  it went to, and the `run_id` and `run_end` (`{ status, at }`) of the run
  its prompt landed in, and `thread_key` for a job with one. A skip `reason` is `previous_fire_not_delivered`,
  `previous_run_still_running`, `daemon_was_down`, `interrupted`,
  `firing_disabled`, `daemon_restarting` (since 1.19.0), or `session_held`
  (since 1.34.0), an open set.
- **Run sessions.** A new-session fire's session records the job in
  `SessionMeta.cron` (`{ job_id, fired_at, thread_key? }`, also on its
  `session_created` event) and is otherwise ordinary.
- **Waiting.** A session targeted by an enabled job with a next fire lists
  `scheduled_job` in `SessionMeta.waiting_on`.

`cron.run` fires a job now, as a scheduled fire would; it is recorded as a
run now and counts toward neither `max_runs` nor the failure count. Each
change and fire sends `cron.changed` to every connection. An unknown job is
`cron_not_found`, a refused value `cron_invalid`, and a failure to read or
write `crons.json` `cron_store_failed`.

### Webhooks

Since 1.96.0 the daemon serves webhooks: URLs whose requests become
messages in an existing session or start new sessions ([webhooks
spec](../specs/webhooks.md)). A `Webhook` is its daemon-assigned `id`
(`wh_` and eight lowercase letters and digits; since 2.0.0, before which it
had no prefix), an optional `title` (at most 96 characters), the `url_token` and `path` (`/hooks/<url_token>`, which a
client puts after `webhook.list`'s `public_base`, else after the address it
reached the daemon at), the optional `prompt`, `target`, `mode`,
`verify`, `filter`, `headers`, `max_per_hour`, `max_concurrent`,
`permission_mode`, and `max_consecutive_failures`, `enabled` with a
`disabled_reason` (`failed` with `failures`, or `disabled` with `by`, an open
set), `created_by`, `created_at`, `counts`, `consecutive_failures`, the
number `waiting` in its backlog, the `history`, and its `threads`.

- **Target.** `{ root }`, `{ subagent }`, or `{ new: <template> }`, as a
  cron job's, but a template's `thread_key` is a `WebhookValueSource`,
  `{ header }` or `{ json: <JSON Pointer> }`, read from each request. Events
  whose keys match go into one session, with the webhook's `mode`;
  `thread_prompt` works as a cron job's, with the origin
  `engine:webhook-<webhook id>`.
- **Checks.** `verify` is `{ kind, secret?, header?, encoding?, prefix? }`
  with `kind` one of `github`, `standard`, `hmac_sha256`, or `bearer`; the
  last three members belong to `hmac_sha256`. The daemon makes a secret
  when none is given and never returns it in a `Webhook`; `webhook.secret`
  reads it.
- **Filter.** Each `WebhookCondition` names one of `header` and `json` and
  the strings `one_of` its value may be; all must hold.
- **Limits.** `max_per_hour`, `max_concurrent`, and
  `max_consecutive_failures` take 0 or less for no limit; absent, the
  `[webhooks]` settings (and 1 for `max_concurrent`).
- **Events.** Each `history` entry is a `WebhookEvent`: `id`,
  `received_at`, `test`, `delivery_id`, `thread_key`, `bytes`,
  `content_type`, the `outcome` (`pending`, `waiting`, `delivered`, or
  `failed` with an `error`, an open set), the `session_id`, and the
  `run_id` and `run_end` of the run it landed in. `counts` holds the events
  `accepted` and the requests `rejected`, `filtered`, `duplicate`,
  `rate_limited`, and `backlog_full`, each with its last time.
- **Sessions.** A session an event created records it in
  `SessionMeta.webhook` (`{ webhook_id, event_id, thread_key? }`, also on
  its `session_created` event).

Each change and each event sends `webhook.changed` to every connection but
a conversation share's guests, which are refused every `webhook.*`
method. An unknown webhook is `webhook_not_found`, an unknown event
`webhook_event_not_found`, a refused value `webhook_invalid`, and a failure
to read or write `webhooks.json` `webhook_store_failed`. The URLs
themselves are served over HTTP, not this protocol: see the webhooks
guide.

### Push notifications

Since 1.30.0 the daemon sends Web Push notifications to the browsers clients
registered ([push notifications spec](../specs/push-notifications.md)): when
a root session settles (its run ended and nothing but a recurring cron job
can start another), when an approval or an ACP agent's question waits for
the user, and when the persistent daemon goes down for a `daemon.restart`
(to every device but the one whose connection asked: the one whose last
`notification.subscribe` came over it) and comes back up. `[notifications]`
configures them.

- **Subscribing.** A client subscribes the browser with the daemon's
  `public_key` (`applicationServerKey`), then sends the subscription's
  `endpoint` (an `https://` URL), `p256dh` and `auth` keys (base64url), and
  a `label` of 1 to 80 characters to `notification.subscribe`. A
  `PushSubscription` as clients see it is `{ id, label, push_service,
  created_at, last_sent_at?, last_error? }`; the endpoint and keys are never
  sent back. A subscription the push service reports gone is removed.
- **Presence.** `client.presence` names the session a connection shows the
  user; the daemon pushes nothing for that session's tree while any
  connection shows it, and since 1.51.0 it marks the tree's root read. It
  lasts until the next call or the connection's end.
- **Errors.** An unknown subscription is `push_subscription_not_found`, a
  refused value `push_subscription_invalid`, and a push folder the daemon
  cannot read or write `push_unavailable`. Each subscription change sends
  `notification.changed` to every connection.

### Daemon status

Since 1.65.0 the daemon reports what it accepts and what it is busy with,
in the handshake's `status`, the `daemon.status` method, and the
`daemon.status` notification:

```json
{ "phase": "starting",
  "tasks": [ { "id": "3", "label": "Moving sessions to the new storage layout",
               "detail": "2026-10", "progress": { "done": 41, "total": 97, "unit": "trees" },
               "blocking": true, "started_at": "2026-11-01T16:05:51Z" } ] }
```

- **`phase`** says what the daemon accepts now:
  - `starting`: the daemon listens but has not opened its engine. It
    answers `handshake` and `daemon.status`; every other request is refused
    at once with `daemon_starting`, whose `status` member carries the
    status. The connection stays open and works as any other once the
    phase becomes `ready`, with no new handshake.
  - `ready`: everything works, whatever tasks are running.
  - `stopping`: the daemon is going down; `restart` is `true` when it
    relaunches. New runs are refused with `daemon_restarting`, and the
    connections close soon after, with code 1012 for a restart.
  - `failed`: startup failed; `error` is the registry error
    `daemon_start_failed`, whose `detail` says why. The daemon exits once
    the connected clients have it, within 5 seconds.

  A phase a client does not know is treated as `ready`.
- **`tasks`** are what the daemon is doing that a user would want to see,
  oldest first: `id` (opaque, stable for the task's life), `label`, and
  optional `detail` for people, optional `progress` (`done`, optional
  `total` and `unit`), `blocking`, and `started_at`. A task that ends is
  dropped from the list. A blocking task holds the daemon in `starting`; a
  non-blocking one, such as a restart waiting for idle, changes nothing a
  client may send. Tasks are free-form: clients show any task the same way
  and never branch on its `id` or `label`.
- **`speech`** (since 1.98.0) is present while the daemon offers
  [voice input](#voice-input): `max_seconds` and `max_bytes`, each absent
  when there is no limit, and since 1.99.0 `recording`, how to record:
  `wav` (16 kHz mono WAV) or `compressed` (the browser's own format); absent
  or unknown, a client records WAV. A configuration reload that adds or removes
  `[speech]` changes it.
- **`workspace_usage`** (since 3.6.0) is `true` while [workspace
  usage](#workspace-usage) is available to this client. Absent means `false`.
- **The notification** carries the whole status. It goes out at most once
  every 250 ms, so a task that starts and ends within that window may
  never be seen, but a phase change goes out at once.

### Restarting the daemon

Since 1.19.0, `daemon.restart` restarts the daemon: it relaunches its own
executable with the same arguments and environment, so a restart applies the
`restart_required` parts of the configuration status and runs a binary
upgraded on disk. Any client holding the token may call it.

- **`when: "idle"`** (the default) waits until no run is active in any
  session and no background call is pending: since 1.35.0 a call still
  running in the background, or one whose result is not yet committed,
  holds the restart too, since the shutdown would end it without a
  report. Meanwhile runs start as usual (`run.start`,
  `session.submit_input`, queued input, a producer's wake, a cron fire,
  `cron.run`), and the restart waits for them too. Only once it is due is
  a new run refused with `daemon_restarting`; queued input and producers'
  messages then wait for the restarted daemon, and a cron fire due then is
  left unclaimed for it (`[cron] missed_grace`). Daemons before 2026-10-29
  refused every new run while waiting and recorded cron fires as skipped
  with the reason `daemon_restarting`, which histories may still hold.
- **`when: "now"`** interrupts the running turns as a stop does; they end
  as cancelled and the restarted daemon closes out anything left. Background
  calls end without a report.
- **A second call** while a restart is scheduled changes its `when`; `now`
  wins. Its `scheduled` is `false`.
- **While it waits**, the daemon stays `ready` and lists a non-blocking
  task for the restart, whose detail counts the runs and background calls
  left; once the restart is due the phase is `stopping` with `restart:
  true` (see [Daemon status](#daemon-status)).
- **The restart** stops the daemon as a shutdown does (runs, plugins,
  runtimes, and MCP servers stop and the session logs and stores are
  flushed), sends the replies already queued, and closes every client
  connection with WebSocket close code 1012 and the reason `restarting`.
  Clients reconnect as after any dropped connection; the handshake's
  `engine_version` tells them when the build changed.
- **`restart_unsupported`** answers a daemon that cannot relaunch itself:
  only `cookie daemon` can, and an engine embedded in a test harness or
  another program cannot.

### Plugins

`plugin.list` returns every configured [plugin](../extend/plugins.md) in the
order its hooks run. A `PluginInfo` is `{ name, state, reason?, tools,
hooks, subscribe_events, subscribe_bus, publish_bus, producer_messaging,
dropped_events, stderr?, ui_path?, has_settings?, settings_missing? }`: its `state` (`disabled`, `starting`,
`connected`, `reconnecting`, `failed`, or `stopped`), why it failed or last
disconnected, the tools it declares and the names of the hooks it
intercepts, what it streams and
publishes, whether its producer messaging is open, how many notifications it
dropped for falling behind, the tail of its standard error, and, while it is
connected with [pages](../development/plugins.md#pages), where they are
(`ui_path`, since 1.80.0: `plugins/<name>/` with the name percent-encoded,
relative to the daemon's web page). `has_settings` and `settings_missing`
(since 1.81.0) say that the plugin declared a
[settings form](../development/plugins.md#settings) and that a required
field of it has no value.

`plugin.settings.get` (since 1.81.0) takes `{ name }` and returns the form
and what a client may see of the stored values: `{ form, values,
secrets_set }`, the values of the fields that are not secret and the names
of the secret fields that have one. `plugin.settings.set` takes `{ name,
values }`: each named field takes its value, or loses it for `null`, and a
field left out keeps its value. The daemon checks the result against the
form, stores it, and tells a plugin that takes settings live or restarts
any other. A plugin with no form, an unknown field, or a value that does not
fit is an error (`plugin request rejected`). A text input of a form may be
`secret` (since 1.81.0), which only plugin settings use.

`plugin.restart` starts a plugin again now: a `failed` or reconnecting
plugin is started at once, and a `connected` one is stopped and started. An
unknown or disabled plugin is an error (`plugin request rejected`). Status
changes arrive as `plugin.changed`.

### ACP agents

Since 1.17.0 the daemon lists the external coding agents its runtimes host
over the Agent Client Protocol (see the
[ACP agents spec](../specs/acp-agents.md)) with its own agents:

- An `AgentDescriptor` of the catalog view's `agents` has the optional
  `runtime` (`runtime_id`, `agent`, the agent's own ID on the runtime, and
  `available`) for an ACP agent exactly one runtime offers, and, since
  1.21.0, `runtimes`, every runtime that offers it. Its ID is the key of the
  runtimes' declarations (`claude`); a session runs it on the one runtime it
  attaches that offers it, so clients show it as runnable for a draft or
  session with exactly one of those attached. Its
  `resolved_fallback` is the synthetic model `acp/<agent ID>`: a run selects
  it like any agent, and the agent chooses its own model. An offering
  runtime that is away, or has the agent disabled, is listed with
  `available: false`; an agent no runtime can run is `runnable_as_root:
  false`. Creating a session, starting a run, or delegating with it is
  refused at once when the session's runtimes cannot run it (none of them
  offers it, two do, or the one that does is away), and attaching a second
  runtime that offers a session's ACP agent is refused.
- The event `acp_session_started` records the ACP session the agent talks
  to the session in (`agent`, `runtime_id`, `runtime_agent`,
  `acp_session_id`, `cwd`, `protocol_version`, `agent_info`, and `how`:
  `new`, `resumed`, or `loaded`). `acp_session_updated` carries what changed
  of the agent's `commands` (its slash commands: `name`, `description`,
  `input_hint`), `options` (its config options: `id`, `name`, `category`,
  `current_value`, `values`), and `plan` (a `plan` display block); each
  member is the whole new value, and clients keep the latest of each.
  Choosing a command sends `/<name> <input>` as the prompt's text.
- Since 1.20.0, `acp_session_started` has `steering` when the agent takes
  messages into its running turn; without it, a message sent to steer waits
  for the agent's next turn, and clients label the Steer action as
  queueing. `acp_session_updated` may carry, each shown once where it
  arrives, a `notice` (`severity` `info`/`warning`/`error`, `title`,
  optional `description`), which was also how a compaction the agent
  reports reached clients before 1.41.0; `steered` (`user_inputs`, the sequence numbers
  of the `user_input_submitted` events, and `producer_messages`): input
  delivered into the running turn, which clients mark on the message; and
  `tool_presentation` (`tool_call_id`, `presentation`): a new title, hint,
  primary argument, arguments, and preview for one of the agent's tool
  calls, which replace the call's own (its tool identity stays). Since
  1.60.0 the daemon stores no `tool_presentation`: the live-only
  `acp_live_update` carries it, and the call's `tool_call_terminated` its
  final `presentation` (see [Live-only stream
  output](events.md#live-only-stream-output)).
- Since 1.41.0, `acp_session_updated` may carry `compaction`
  (`compaction_id`, `state` `in_progress`/`completed`/`failed`/`cancelled`,
  and `summary` when it completed with one): a compaction of the agent's
  own conversation, recorded once as it starts and once as it ends.
  Clients show it as they show the session's own compaction; a failure
  also carries a warning `notice` saying why. It may also carry
  `session_message` (`direction` `received`/`sent`, `peer`, the other
  session as the daemon named it then, and `text`): a message between the
  agent's sessions, such as a subagent's task or its report, which clients
  show as they show a producer message. Before 1.41.0 both were `notice`s.
- Since 1.50.0, `acp_session_updated` may carry `background_ended`
  (`tool_call_id`, `tool`, `display`, `started_at`, and `exit_code` and
  `signal` when the agent reports them): a command of the agent's that ran
  in the background after its tool call ended, such as Claude Code's
  background shell, has ended. It is recorded where the end arrives,
  between runs too, before the run the end may wake, and clients show it
  as they show a background call's report. Since 1.111.0 it may carry
  `dropped` instead of an exit, when cookie stopped following the command
  without the agent reporting its end: `forgotten` (the user forgot it with
  `session.background.delete`) or `session_replaced` (the agent's session
  that ran it was replaced by a new or forked one); an unknown value reads
  as `forgotten`. Such a command may still run, and its end never settles.
- Since 1.52.0, `acp_session_updated` may carry `prompt_context`: the text
  blocks cookie gave the agent's session, as its system prompt or ahead of
  its first prompt's input, recorded as they are sent. Since 1.58.0 they
  are, in a model's system prompt order, the agent document's body, the
  attachments, the tool instructions, and the skill listing, then the
  memory snapshot turn (before, the tool instructions, the skill listing,
  the attachments, the memory snapshot turn, and the body), and
  `prompt_context_system_prompt` says whether they went as the agent's
  system prompt (`true`) or ahead of its first prompt (`false`). Clients
  show them as the session's system prompt row, less the memory snapshot
  turn the memory row shows.
- Since 1.23.0, `acp_session_updated` may carry `context` (`used`, and
  `size` when the agent reports its window): the agent's context use from
  its latest `usage_update`, recorded as it changes. The agent's turns
  report no usage, so clients show `used` as the session's context, of a
  window of `size` tokens, until a model's turn reports its own. Since
  1.60.0 `acp_live_update` carries it as it changes, and the session
  stores it once per run, before the run's end, when it changed.
- Since 1.23.0, an option of `options` may have `kind: boolean` (left out
  for a select): an on/off option whose `current_value` is `true` or
  `false` and whose `values` are `true` (On) and `false` (Off), so a client
  that reads every option as a select can still set it.
  `session.agent_option.set` takes `"true"` or `"false"` for it, and the
  daemon sends the agent a boolean.
- The agent's turns are model turns of `acp/<agent ID>`; the calls it
  reports are tool calls whose `tool.source` is `acp` (`agent`,
  `runtime_id`), and the calls it makes of cookie's tools through the MCP
  bridge are ordinary tool calls of its turn.
- `session.agent_option.set` changes one of the session's options and
  answers the options after the change.
- Since 1.26.0 each entry of an agent's `runtimes` (and `runtime`) has
  `options`, the config options a new ACP session of the agent starts with
  on that runtime, as the daemon last saw them with the agent document's
  `acp.mode`, `acp.config`, and `models` applied, and `input_media`, the files the
  agent takes in a prompt (`image`, `audio`, and `text` entries, as
  `input_media` on a model); both are empty until the agent has started
  there. A draft offers those options, the `model`-category one as its
  model and the `thought_level` one as its variant, and sends its choices
  as `session.create`'s `agent_options` (`[{ option_id, value }]`, at most
  64, each option once; refused for an agent that is not an ACP agent).
  The session records them as `acp_session_updated.starting_options`, and
  each new ACP session of the session applies them after `acp.config`
  and the document's `models`;
  one the agent does not offer then is skipped with a diagnostic.
- The display block `plan` (`entries`, each `content`, `status`
  `pending`/`in_progress`/`completed`, optional `priority`
  `high`/`medium`/`low`).

### Questions

Since 1.25.0 an agent of a run can ask the user a question: an ACP agent's
`elicitation/create` (see the [ACP agents spec](../specs/acp-agents.md)).
The run waits on it, and clients show it as waiting on the user.

- `elicitation_requested` (run-bound) carries `elicitation_id`, `agent` (who
  asks), the optional `tool_call_id` it belongs to, `message`, and exactly
  one of `form` and `url`. A `form` has an optional `title` and
  `description` and `fields`, each with `name` (its member in the answer),
  optional `title` and `description`, `required`, and `input`, tagged by
  `type`: `text` (`min_length`, `max_length`, `pattern`, which is shown but
  not checked, `format` `email`/`uri`/`date`/`date-time`, `default`),
  `choice` (`choices`, each `value`, `title`, optional `description`;
  `default`), `multi_choice` (`choices`, `min_items`, `max_items`,
  `default`), `number` and `integer` (`minimum`, `maximum`, `default`), and
  `boolean` (`default`). An input of a type a client does not know cannot be
  filled in; a question with neither `form` nor `url` can only be declined
  or cancelled. A `url` question asks the user to open the page (show the
  whole URL and its host first); accepting means the user agreed to open
  it.
- `elicitation.respond` answers it: `accept` with `content`, the form's
  values by field name (text and choices as strings, multi-choices as
  arrays of strings, numbers, booleans), `decline`, or `cancel`. The daemon
  checks an accepted form against its fields and refuses a value that does
  not fit with `elicitation_answer_invalid`, leaving the question waiting.
- `elicitation_resolved` records the answer: `elicitation_id`, `action`,
  `content` for an accepted form, `answered_by` (`user`; `unattended`, a
  decline for a session whose permission mode is `auto_approve_n` or a
  headless run; `run_ended`, a cancel as the run was cancelled or ended;
  `completed`, an accept when the agent reported that the URL's interaction
  finished; `unsupported`, a decline of a form with a required input this
  daemon cannot show), and the daemon's `reason` when it answered. Clients
  stop showing a question when it is resolved or its run finishes.

### Provider sign-in

A provider whose descriptor lists `sign_in_methods` is connected by a browser
sign-in instead of typed credentials (since 1.49.0); a sign-in method is
never in `auth_methods`, so older clients do not offer it, and
`provider.connect` refuses one with `provider_sign_in_rejected`. The daemon
holds the PKCE verifier, does the code exchange, and keeps the tokens; only
the single-use authorization code crosses the connection.

1. The client binds a loopback listener on `redirect_path` and calls
   `provider.auth.begin` with its `http://127.0.0.1:<port><redirect_path>`.
   A client that cannot listen (a web page) names any port and asks the user
   to paste the address the browser fails to load; a page served from
   loopback, on the daemon's machine, passes null and lets the daemon listen.
2. The user signs in at `authorization_url`.
3. The client hands the address the browser landed on to
   `provider.auth.complete`. When the daemon listened itself,
   `provider.auth.completed` reports the outcome instead.

The connected provider's `sign_in_account` names the account, and
`sign_in_required` turns true when the sign-in can no longer refresh; the
user signs in again with the same flow. `provider.disconnect` signs out and
revokes the sign-in. Every failure is `provider_sign_in_rejected`, whose
`reason` starts with the sign-in's own code: `sign_in_denied`,
`sign_in_not_eligible`, `sign_in_scope_missing`, `sign_in_state_mismatch`,
`sign_in_expired`, `sign_in_not_pending`, `sign_in_client_rejected`,
`invalid_redirect_uri`, `invalid_callback`, `sign_in_required`,
`sign_in_failed`, `sign_in_unsupported`, `sign_in_method_unknown`, or
`sign_in_method_not_connectable`.

### Refreshing the catalog

`catalog.refresh` asks the daemon to check models.dev and, when there is a
usable ChatGPT sign-in, the ChatGPT model list. It requires a JSON-RPC
request ID and takes no arguments. Only owner connections may call it;
share guests can still read `catalog.get`. Clients on older daemons keep
reading the catalog without offering a refresh.

The reply reports each source separately, for example:

```json
{ "models_dev": "unchanged", "chatgpt": "skipped" }
```

| Outcome | Meaning |
| --- | --- |
| `changed` | The daemon accepted new catalog data from this source. |
| `unchanged` | The source was checked and its catalog data did not change. |
| `skipped` | The source was not eligible for refresh, for example when ChatGPT is not signed in. |
| `unavailable` | The daemon could not obtain or apply usable catalog data from the source. |

A source failure does not make the whole RPC fail. The reply contains no
upstream errors, credentials, or snapshot. Continue to read the model view
through `catalog.get` and the `catalog.changed` stream: the daemon publishes
view changes there, including availability changes with unchanged catalog data.

### The catalog view

`catalog.get` returns, and `catalog.changed` carries, a
`ModelCatalogView`:

```json
{ "revision": "<opaque>",
  "catalog": { "source": "network", "stale": false, "age": "current",
               "provider_quarantine_count": 0, "model_quarantine_count": 0,
               "last_error": null },
  "providers": [ … ], "models": [ … ], "agents": [ … ] }
```

- **`revision`** is one opaque string: it changes whenever anything the view
  shows changes. Clients compare it and send it back, never parse it.
  `provider.connect` and `provider.disconnect` take the revision of the view
  their form was filled from as `expected_revision`; a view whose catalog (for
  a connect) or provider state (for a disconnect) has changed since is
  refused with `catalog_revision_conflict` or `runtime_revision_conflict`,
  and the client reads the view again.
- **`catalog`** says where the model catalog stands: its `source`
  (`network`, `cache`, or `bootstrap`), whether it is `stale`, its `age`
  (`current`, `older_than_seven_days`, or `older_than_thirty_days`), the
  records it quarantined, and its nullable `last_error`.
- **`providers`, `models`, and `agents`** are client-facing descriptors only:
  no frozen model bindings, recipe identities, fingerprints, compiler versions,
  or the internal revisions and counters the view's `revision` stands for.
  `models` lists only selectable models; an agent's `resolved_fallback` names
  model selections. Since 1.22.0 an agent also has `unset_models`, the
  configuration fields (`default_model`, `small_model`, `utility_model`) its
  `models` entries name that are not set, omitted when empty; those entries
  are skipped. Since 1.56.0 an agent has `official`, `true` for an
  [official agent](../extend/agents.md#official-agents) (omitted when
  `false`), and its `official_version`. Since 1.72.0 an agent that cannot
  run has `unavailable` (see below), and the list also holds documents that
  are no agent now, with `runnable_as_root` false: an ACP document whose
  declaration no runtime has, and a document whose `inherit` target does not
  exist yet.
- **`unavailable`** (since 1.72.0, optional) is an `AgentUnavailable`:
  `reason`, an open label (`disabled`, `no_model`, `inherit_missing`,
  `acp_not_offered`, `acp_declaration_disabled`,
  `acp_runtimes_unavailable`); `target`, the tree path an
  `inherit_missing` document inherits; and for `no_model` the `entries`
  (at most 32) that gave no model, each `{ entry, model?, problem,
  variant? }`, `problem` an open label (`field_unset`,
  `provider_not_connected`, `provider_needs_setup`, `model_not_offered`,
  `variant_not_offered`). Clients list an unavailable root agent with the
  reason and never select it; an agent the user turned off (`disabled`,
  `acp_declaration_disabled`) only in the agents panel. Starting a run of
  one, or delegating to one, fails with `agent_unavailable` and its
  `reason`.
- **`default_agent`** (since 1.56.0, optional) is `[agents] default`: the
  agent a client preselects for a new session when nothing else chooses
  one. Without it the default is `primary`.
- **`input_media`** on every model says what it accepts in user input, one
  entry per kind (an open label: `image`, `pdf`, `audio`, or `video`; and
  `text`, which only an ACP agent's `AgentRuntime.input_media` lists):

  ```json
  { "kind": "image", "mime_types": ["image/jpeg", "image/png"],
    "max_bytes": 7864320, "max_dimension": 16384, "max_pixels": 16777216,
    "max_count": 20 }
  ```

  The limits are effective: the lowest of the model's catalog capability, the
  delivery limits of its adapter family for a user turn, and the attachment
  caps (20 MiB, or 25 MiB for video). `mime_types` lists the model's types an
  upload can be recognized as from its content; `max_dimension` and
  `max_pixels` are present for images. A kind absent from the list is not
  accepted: clients offer attachments only for the kinds of the session's
  selected model and check sizes before uploading.

### Model availability

Unusable models are visible instead of silently dropped. Each
`ProviderDescriptor` carries:

- `model_counts`: `available`, `quarantined`, `unsupported`, `needs_setup`, and
  `needs_credentials` counts over the provider's catalog rows (deprecated,
  disabled, and non-text models are not counted).
- `unavailable_models`: one entry per unusable model with `id`,
  `display_name`, `kind` (the four unavailable kinds above), and a nullable
  `reason` (the quarantine code or compiler reason). The list is strictly
  sorted by `id` and is populated only for configured (authored or stored)
  providers; unconfigured providers report counts alone.
- `documentation_url` and `environment`: the models.dev `doc` URL and `env`
  variable names. They are display hints; cookie never reads those variables.


## Steering

### Goal/producer integration handoff

The engine implements these methods through its per-session actor. Goal mutations
are root-only; producer inspection is available for any owned session.
Tool calls declare their output channels, and results carry terminal output
references and a display independent of their output.

| Surface | Public contract | Implementation owner |
|---|---|---|
| Goal projection | `GoalState`, `GoalItem`, `GoalRequirementStatus`, `GoalStatus`, `GoalId` | Engine; TUI renders durable events |
| Goal read | `SessionGoalGetParams/Result`, `get_session_goal` | Engine; TUI/clients call async API |
| Activation | `SessionGoalSetParams/Result`, `set_session_goal` | User-only root command, rejects active, paused, or blocked goal |
| Lifecycle | `SessionGoalLifecycleParams/Result`, `change_session_goal_lifecycle`, `GoalLifecycleAction` | User-only root pause/resume/cancel; reject stale/terminal goal |
| Model tools | `GoalGetParams/Result`, `GoalSetParams`, `GoalUpdateParams/Result` | Root-only `goal_read`/`goal_create`/`goal_update`, frozen at run admission |
| Runtime inspection | `SessionProducersParams/Result`, `session_producers`, `ProducerRegistration`, `ProducerSourceState` | Session runtime snapshot, not global catalog snapshot or persistence |
| Producer messaging | `Producer{Register,Send,Discard,Unregister}Params/Result` | `producer/*` requests of plugins and runtimes; SDK mirrors register/send/discard/unregister |
| Recovery handshake | `RecoveryStartParams`, `RecoveryCompleteParams/Result`, `RecoveryOutcome` | `producer/recovery/start` daemon notification (no deadline/response); completion request |

Goal activation accepts an optional `selection: RunSelection`, including agent,
model, variant, and preset. The engine validates and persists this selection
before scheduling a wake, so it survives waiting for producers and restarting.
Lifecycle requests accept `selection` only with `action: "resume"`; pause and
cancel reject a supplied selection. Resuming without it preserves the goal's
previous selection. If activation omitted it and no later resume supplied one,
automatic runs use the latest persisted run selection, falling back to the
session's creation selection. None of these changes mutate an already-running
turn's frozen selection or attribution.

Since client protocol 4.0.0, `GoalState` exposes the ordered `requirements`,
optional `reason`, and `started_at` and `updated_at` timestamps from the goal
events. `GoalItem { description, status }` has no item ID. Its statuses are
`pending`, `in_progress`, and `completed`. An unknown requirement status is
unmet; only `completed` counts toward completion. `blocked` is a goal status,
not a requirement status.

`GoalSetParams { objective, requirements? }` lets the model start a goal when
none is active, paused, or blocked, as `session.goal.set` does. The model's
call introduces the new goal in its tool result. A goal started by the user
is introduced in its first committed reminder instead.

`GoalUpdateParams { requirements?, status?, reason? }` applies only to the
active goal. Supplying requirements replaces the whole list; omitting them
keeps it. The model can request `completed` or `blocked` with a nonblank
reason. Completion is never implied by the requirement statuses: it needs
an explicit transition with evidence and a nonempty list whose requirements
are all completed. A combined update commits the replacement and transition
in one event, at the next revision. Stale work cannot update a successor
goal; the model need not supply IDs or revisions. The objective is immutable.

The user may pause an active goal, resume a paused or blocked goal, or
cancel any unfinished goal. `SessionGoalLifecycleParams` still requires
`goal_id` and `expected_revision` and refuses stale controls. Resuming a
blocked goal carries its reason as context. Only an active goal can schedule
reminders. The goal tools declare no permission: they are published to every
root run (an ACP agent's only while a goal is active, paused, or blocked).

See [Events](events.md#goal-and-producer-contracts) for admission/commit
coverage and owned-message discard, and [Plugin development](../development/plugins.md#producers)
for method names, idempotency, recovery, and the no-implicit-registration requirement.

### What a session waits on

Since 1.9.0 every `SessionMeta` carries `waiting_on`: what will start the
session's next run without the user, each kind once and in this order, and
omitted when nothing will. It is an open enum; a client reads a kind it does
not know as something the session waits on.

| Kind | The session waits on | Source |
|---|---|---|
| `goal` | Its goal, which is active: goal mode keeps scheduling runs. A paused, completed, or cancelled goal schedules none. Root sessions only. | The fold of the goal events, so the metadata cache and a rebuild of it keep it |
| `background_call` | One of its background calls, whose `<background_result>` starts a run | The daemon's live background calls |
| `subagent` | A direct child running a turn on its own (one `session.background.list` lists), a background delegation still queued or running, or a direct child that itself waits on a background call, an external producer, or a subagent (recursively), so it can still wake and report; its `<subagent_report>` starts a run | The daemon's live runs, delegations, and its children's live waits |
| `external_producer` | A plugin or runtime that holds a live producer registration for the session and may send to it | The daemon's live registrations |

The last three end with the daemon: a restart kills background calls and
drops registrations, so they are never written to the metadata cache and a
client never shows one a restart ended. A delegated session reports its own
background calls, subagents, and producers; its parent reports its turns as
`subagent`. Accepted producer messages that have not started a run yet are
not listed: a message to an idle session starts its run at once, and one
queued behind a running run starts the next.

`waiting_on` is reported whatever `status` says. A session list shows a
session the user must answer (`needs_you`, below) as waiting for them, else
one that is `running` as running, else one that waits on something as
waiting, else a failed, cancelled, or interrupted last run as a problem, and
nothing for an idle or completed one; `cookie_agent_client_state::activity`
implements that order. `session.changed` `upserted` announces every change:
a goal activated, paused, resumed, completed, or cancelled; a background
call detached or reported; a child's turn started or ended; a delegation or
external registration made or dropped; a child started or stopped waiting
on something live. A session the daemon evicted from memory keeps reporting
what it waits on. A 1.8 daemon sends no `waiting_on`.

### What waits for the user

Since 1.101.0 a `SessionMeta` carries `needs_you`: what waits for the
user's answer in the session or in any session below it, each kind once and
in this order, and omitted when nothing does. It is an open enum; a client
reads a kind it does not know as something waiting for the user.

| Kind | Waits for the user |
|---|---|
| `approval` | An approval escalated to the user, from its `escalated` step until a user decision or its finalization |
| `question` | An agent's question (`elicitation_requested`), until `elicitation_resolved` |

A root therefore reports what waits anywhere in its tree, which is how a
session list shows a root whose subagent asks. It is reported whatever
`status` says: a run that asks stays `running` while it waits.
`session.changed` `upserted` announces the session and every session above
it each time the kinds change. The daemon folds it from the records as they
are appended and never stores it: a restart ends the runs that asked. A
1.100 daemon sends no `needs_you`.

### Subagent counts

Since 1.119.0 a root session's `SessionMeta` carries `subagents`, how many
subagents its tree holds at any depth, and `running_subagents`, how many of
them run now; each is left out when 0, and both are always 0 on a delegated
session. They let a session list offer a root's tree, and show its running
subagents, without reading every tree: a client reads a root's tree with
`session.tree` only when it shows it. The daemon counts from what it keeps
of a loaded tree, and for a tree it has not loaded from the directory its
subagents are filed in (where nothing runs), never from a log, and never
stores the counts. `session.changed` `upserted` announces the root each
time a change in its tree moves them: a subagent created, deleted, or
starting or ending a run. A 1.118 daemon sends neither.

### Unread sessions

Since 1.51.0 a root session's `SessionMeta` carries `unread: true` (left out
when false) while it has a finished turn, an approval, or a question the
user has not seen ([spec](../specs/unread-sessions.md)). The daemon marks a
root unread when it settles (the case that sends a settle push), or when an
approval in its tree escalates to the user or an ACP agent there asks a
question, while no connection reports presence (`client.presence`) on a
session of its tree; `[notifications]` decides only whether a push goes
out. A `client.presence` naming any session of the tree marks the root
read, and `session.unread.set` marks roots either way. The state lives in
`<data_root>/unread.json` and survives restarts; it is not in the session
log, so it moves neither `last_event_seq` nor the activity times.
Delegated sessions are never unread. Each change sends `session.changed`
`upserted`. A 1.50 daemon sends no `unread` and answers
`session.unread.set` with `-32601`.

### Pinned sessions

Since 1.66.0 a root session's `SessionMeta` carries `pinned: true` (left
out when false) while the user has it pinned
([spec](../specs/session-pins-and-filters.md)). `session.pin.set` pins or
unpins roots; a delegated session is skipped with `not_a_root_session`, as
`session.unread.set` skips it. A pinned root is listed whatever
`session.list`'s window, and clients show it with the sessions at work. The
state lives in `<data_root>/pinned.json` and survives restarts; like
`unread`, it is not in the session log and moves neither `last_event_seq`
nor the activity times. Each change sends `session.changed` `upserted`;
deleting a session forgets its pin. A 1.65 daemon sends no `pinned` and
answers `session.pin.set` with `-32601`.

### Archived sessions

Since 4.5.0 a session's `SessionMeta` carries `archived_at` while it is
archived: packed away, with everything it delegated, into one compressed
file next to where its folder was
([very large sessions](../specs/large-sessions.md) section 3). Since 4.6.0
`session.archive` archives a root with its whole tree; a subagent is never
archived alone by request (`not_a_root_session`), only by the daemon's
automatic archiving ([Sessions](../engine/sessions.md)). Archiving is refused
with `session_tree_active`, naming the `active_session_id` and its `state`,
while a session of the tree runs, waits for approval or input, has queued
input, or has background work.

An archived root leaves the default `session.list` and shows in
`session.list` with `archived: true`. An archived subagent stays in
`session.tree`, marked by `archived_at`. Its events cannot be read:
`session.get` answers with `archived`, what the session's Archived page
shows, and requests that read or change its history (`session.resume`,
`session.fork`, `session.revert`, a run) are refused with `session_archived`. `session.unarchive` unpacks the
archive that holds the session, sends `session.changed` `upserted` for each
session it brought back, and records `session_unarchived` as a diagnostic in
the head's log, which also restarts the clock for automatic archiving. An
archive packed inside it, a subagent archived before its root, stays
archived. Deleting an archived root deletes its archive. A 4.5 daemon
answers `session.archive` and `session.unarchive` with `-32601`.

### Prompt cache compaction

Since 1.78.0 a session's `SessionMeta` carries `cache_compaction` while the
daemon plans a compaction shortly before the session's prompt cache expires
([compaction](../sessions/compaction.md#before-the-cache-expires)): `at`, when
it starts; `expires_at`; `next_fire` and `job_id`, the scheduled job that
wakes the session after expiry, when one decided it; and `running: true`
while it runs. It is live state, never stored: each change sends
`session.changed` `upserted`, and a restart drops it until the daemon plans
again. A client counts the cache down from the latest
`model_usage_recorded`'s `cache_ttl` and its request time; `cache_compaction`
only adds the plan. A 1.77 daemon sends neither.

### Held sessions

Since 1.34.0 a session whose run the user stopped (`run.cancel`) while
something could start the next one on its own, or whose runs failed more
than `[model_retry] standard_retries` times in a row, is
**held** ([spec](../specs/held-sessions.md)). Nothing starts a run of it on
its own: its pending producer messages wait, goal reminders stop, a plugin's
or runtime's `producer.send` is refused with `producer_rejected`, a cron
fire into it is skipped as `session_held`, and mail from any agent but its
parent fails with `send_message:recipient_held`. The engine's own reports
(subagent turns, delegations, background calls) are accepted and wait.

`SessionMeta.held` carries the reason while it lasts, from the latest
`automatic_runs_held` event. It ends with `automatic_runs_resumed`, written
by `session.held.resume` or by the parent's mail to its subagent, or with
any input the user submits; the failure count starts over then, except
after a `restarted` hold (below). Clients show the hold and offer **Resume**
in place of Send; a session held for failures sends a push notification, one
the user stopped does not.

### Restart recovery

Since 3.0.0 a run **ended by a restart**, one that ends `interrupted` with
reason `daemon restart` (a crash, recorded when the session is adopted) or
`cancelled` by the origin `engine:shutdown` (a clean shutdown), holds its
root session with `HeldReason::Restarted { how, background_calls,
subagents }` ([spec](../specs/restart-recovery.md),
[guide](../engine/sessions.md#restart_recovery)). `how` is `crash`, `shutdown`, or
`unknown`; the two counts, omitted when zero, are the background calls and
subagents the restart ended. The hold refuses and keeps producers exactly as
the `stopped` and `failing` holds do. A subagent is not held.

With the hold the engine records the **restart notice**, a producer message
owned by `{ "type": "restart" }` whose idempotency key is `restart:<run ID>`,
so the run gets one notice however often recovery runs. Its body is a
`<daemon_restarted at how>` block for the model. The run that Resume or the
user's next input starts admits the notice first, then the other pending
producer messages, then the queued inputs and the steered inputs the cut-off
run never admitted (submitted as `user_input_submitted` in the order they
were sent), then the new input. `session.queue.dismiss` discards a notice
that has not been admitted yet, recording `producer_message_discarded` under
the client's origin; it refuses any other message.

A restart's hold and its resume keep the failure count from before it, and
the run the restart ended counts neither way, so the resumed run's failure
counts toward `standard_retries` as it would have.

`session.list` cannot know a crashed root's state without opening its log,
so a root whose list entry says `running` while no run of it is live in the
daemon is listed `interrupted` with `held` `{ "type": "restarted", "how":
"unknown" }`; adopting it replaces that with its real state. At startup the
daemon adopts such roots within `[restart_recovery] scan_window` and, with
`auto_resume`, resumes them.

### The queue

Since 3.1.0 a `SessionMeta` carries `queue`: every input that came in for
the session and was not sent to its model yet, in the order the model gets
it, whatever the session's state ([spec](../specs/restart-recovery.md)
section 5). Each `QueueItem` has:

- `kind`, an open enum: `user`, `restart_notice`, `subagent_report`,
  `background_result`, `agent_mail`, `cron`, `webhook`, `plugin`,
  `runtime`, `goal`, or `acp_agent`;
- `mode`: `steer` when it goes in at the running run's next step, `queue`
  when it waits for the next run;
- `title`: a one-line label of at most 96 characters, the user's text or the
  producer's description (else its first line);
- for the user's item `seq`, the `user_input_admitted` or `user_input_queued`
  event `session.recall_input` takes, and `origin`; for a producer's item
  `message`, which `session.queue.read` and `session.queue.dismiss` take,
  and `producer_owner`;
- `take_back` (the user's steered and queued messages: `session.recall_input`
  takes them back), `dismiss` (the restart notice only), and `delayed_until`,
  when a retry's backoff delays the run that takes them.

The order: the restart notice; while a run goes, what its next step takes
(the user's steered messages and the producers' steered messages, by seq),
and when none goes every producer message and the user's messages admitted
outside a run, by seq; while a run goes, the producers' messages that wait
for its end; then the user's queued messages, with the steered ones a
restart carried over. An item leaves when a run admits, claims, or consumes
it, or when it is recalled or dismissed, and `sessions.changed` `upserted`
reports each change. `queue` is live state: it is empty for a session whose
log the daemon has not loaded. The events the clients folded the pending
inputs from before (`user_input_admitted`, `user_input_queued`, and the
rest) stay as they were.

### Where a root's subagents work

Since 1.10.0 a root session's `SessionMeta` carries `delegated_attachments`:
the attachments its subagents were created with that it records neither as
its own `attachments` nor as delegated before, in the order they brought
them, `global` aside, and the same runtime, capability, and workspace once.
It is the fold of the root's `delegated_attachments_added` events (see
[Events](events.md)), so the metadata cache keeps it. It only grows: a child
that finishes or is evicted, and a detach on the root, leave it as it is. A
client builds a root's badges from `attachments` followed by
`delegated_attachments` (`cookie_agent_client_state::badges`), and a child's
from its own `attachments` only. A delegated session's list is empty, and a
1.9 daemon sends none.

### User steering

`session.submit_input` with `mode: "steer"` steers the active run: it
immediately appends `user_input_admitted` and returns the admission's
`user_input_seq`; admission does not change model history. At each completed
tool batch and no-tool completion boundary, all pending inputs are promoted
FIFO as separate `user_input_submitted` events before the next request. A
no-tool boundary with no pending input completes the run. Terminal run events
void anything still pending.

### The session's model selection

A session has one model selection (agent, model, variant, preset) that every
client shares. `session.select_model` validates a selection as a run start would
and appends a runless `session_model_selected` event under the caller's origin;
selecting what the session already has records nothing and returns
`{ "changed": false }`. `cookie_agent_protocol::SessionModelState` folds the
session's selection from its events: the creation selection, then each run's
selection and successful fallback, with an explicit pick replacing it and
dropping any fallback the session had settled on. A run started without a
selection (`session.submit_input` with `selection` omitted, or a queued input
queued that way) uses it, and clients keep their drafts at it, so the latest
pick from any client is what the next message runs on. A request that names its
own selection still runs on that one.

### Submitting from several clients

`session.submit_input` is how clients send a message without first finding out
whether the session is running. On the session's actor it either starts a run
(`{ "outcome": "started", "run_id" }`), or, while a run is active, follows
`delivery`:

- `steer` admits the input into the run (see [User steering](#user-steering)):
  `{ "outcome": "steered", "run_id", "user_input_seq" }`.
- `queue` appends a runless `user_input_queued` event holding the input, its
  selection, and `client_run_id`: `{ "outcome": "queued", "queued_seq" }`.

A run that starts or ends while the request is in flight only changes which
outcome happens; the daemon retries a few times before answering with a
`session_running` conflict. An omitted `selection` means the session's current
selection. A plugin that handles the input yields `{ "outcome": "handled",
"reason" }`.

`client_run_id` is the input's key in every mode (since 4.2.0, see
[send feedback](../specs/send-feedback.md)): a client chooses one per
message and reuses it for every retry, after a lost answer or a reload. A
submission whose key already started a run (one still setting up, or one that
recorded the input), made a queue entry, or was admitted as a steer answers
with that outcome and records nothing, whatever its `mode`; the steers a
daemon remembers this way are its latest few hundred since it started. The
daemon records the key on the input's `user_input_submitted` or
`user_input_admitted` as `client_input_id`. While the start waits on a slow
step, the daemon publishes live-only [`run_preparing`](events.md#run-preparation)
events naming it.

When a run completes normally, the daemon starts a run with the oldest queued
input under the origin of the client that queued it; that run's `run_started`
carries the entry's `client_run_id`, which removes it from the queue. A failed,
cancelled, or interrupted run voids every queued input, and the daemon appends
`user_input_queue_voided` when a queued input cannot start at all. A run a
daemon restart ended voids nothing (since 3.0.0, see
[Restart recovery](#restart-recovery)): the queue is carried, and the next run
that starts, whatever its `client_run_id`, takes every entry. Clients
reduce the queue with `cookie_agent_protocol::QueuedInputs`, as the daemon does.

`session.recall_input` takes back one pending steered input or one queued input
by its seq. Any client may, another client's input too: the recall is recorded
under the origin of the client that asked, and the content goes back to it. A
pending input is withdrawn with
`user_input_recalled` and a queued one with `user_input_queue_recalled`; both
return `{ "outcome": "recalled", "content" }`, the input's content for editing. An input that was already promoted,
started, or voided returns `{ "outcome": "gone" }`.

`run.start` on a session whose run is active fails with code `-32602` and
`RunStartConflict` data whose `code` is `session_running`, so a client can fall
back to `session.submit_input`.

## Revert and fork

`session.revert` is idle-only. The target must be a positive existing
sequence, and `expected_last_seq` must be the session's current last event
sequence: a session that has moved on since the client looked (another client's
turn, say) is refused with the error `stale_revert`, whose data carries
`current_last_seq`, so a revert never
deletes what the requester has not seen. The engine removes every event after it from the log (a run left with
nothing but its `run_started` goes too), closes any run, tool call, internal
agent, or approval the cut left open, and deletes the subagent sessions created
by removed delegations; a running one refuses the revert. Later appends reuse
the freed sequence numbers. Subscribers receive a `rewound` notification (see
[Subscriptions](events.md#subscriptions)).

`session.fork` takes a `client_fork_id`: while the daemon runs, a retry with the
same key and target returns the first fork instead of making another, and the
same key with a different target is an `idempotency_conflict`.
`session.fork` may read an active source and copies a persisted prefix. It
cuts where a revert to the same sequence would: a run the prefix would leave
with nothing but its `run_started` is left out, so a fork to just before a
message leaves out the run that message starts. The prefix needs no
submitted message, so a session forks before its first message too (both
since 1.79.0). The fork copies that prefix exactly under a new session ID,
closes any copied in-flight run locally, appends ` (fork)` to the title, and
continues with new physical sequences.

## Delete

`session.delete { session, expected_last_seq }` deletes a root session's
whole tree from disk: the root, every delegated session under it, their
events and metadata, and the tree's artifacts. Nothing is kept for undo, so
clients ask the user first.

`expected_last_seq` is the root's `last_event_seq` from the metadata the user
confirmed. The delete is refused, changing nothing, when:

- the session does not exist (`session_not_found`);
- it is a delegated session (`not_a_root_session`, with its
  `root_session_id`): a tree is deleted through its root;
- a session of the tree has an active run, a compaction, or a subagent
  waiting for a slot (`session_tree_running`, with the busy
  `running_session_id`);
- another cookie process holds the tree's `owner.lock`
  (`session_owned_elsewhere`);
- the root's last event is no longer `expected_last_seq`
  (`session_changed`, with `current_last_seq`).

The checks run in this order, so a running tree is `session_tree_running`
even when its guard is stale too, as it is while a run streams past the
listed `last_event_seq`; `session_changed` means the tree is idle and moved.

A tree this daemon does not hold is deleted under its lock without being
opened, so nothing is appended to it first. The tree's background calls are
stopped without a report and its uploads in progress are dropped. The daemon
moves the tree's directory aside to a `.deleted-<root>-<id>` tombstone in
`sessions/`, which commits the delete, forgets the tree, journals the
deletion so listings drop the root, sends
`session.changed` `removed` for each deleted session (the root first) to
every connection, and removes the tombstone; a daemon that stopped in between
removes the tombstone, and drops the root from its listings, when it next
starts. Each connection's
subscriptions to the deleted sessions end with them: no further
`event.subscription` arrives for them and `event.unsubscribe` answers
`false`. The result is `{ "deleted": [<root>, <descendants>…] }`.

## Notifications

| Notification | Payload |
|---|---|
| `catalog.changed` | The previous view's `revision`, the complete new [catalog view](#the-catalog-view), and the change reasons, sorted and without repeats |
| `event.subscription` | One stored event, live-only stream output, a session sequence gap, or a rewind |
| `event.plugin` | Session-scoped non-durable plugin event |
| `session.changed` | One session index change: `upserted`, `removed`, `approvals_changed`, `permission_mode_changed`, or `resync` |
| `mcp.changed` | MCP server configuration or status changed; optional `failures` |
| `runtime.changed` | A runtime template was registered or an instance's status changed; optional `failures` |
| `background.changed` | A subscribed session's background calls changed: `session_id` and its current `calls` |
| `plugin.changed` | A plugin's status changed; an empty object |
| `machine.changed` | The machine registry changed, or a runtime joined a new machine; an empty object |
| `memory.changed` | A memory file changed through the daemon; an empty object |
| `asset.changed` | An asset was written, renamed, or deleted through the daemon; an empty object (since 1.67.0) |
| `share.changed` | A share link was made, changed, revoked, or removed with its asset; an empty object (since 1.86.0) |
| `star.changed` | The star card's state changed; ask `star.status` again. An empty object (since 1.106.0) |
| `project.changed` | A project was created, changed, or deleted; an empty object |
| `cron.changed` | A cron job was created, changed, fired, or deleted; an empty object |
| `webhook.changed` | A webhook was created, changed, received an event, or was deleted; an empty object |
| `forward.changed` | A forward was made, changed, or deleted, or its status or counts moved, at most once a second (since 1.109.0); an empty object |
| `file.op.changed` | A copy, move, or upload of files changed: the whole `FilesOp`, on every change of state and at most four times a second as bytes move (since 1.115.0) |
| `notification.changed` | A push subscription was added, changed, or removed (since 1.30.0); an empty object |
| `daemon.status` | The daemon's status changed (since 1.65.0): the new status, as the `daemon.status` method answers it. At most one every 250 ms, but a phase change goes at once; see [Daemon status](#daemon-status) |
| `onboarding.changed` | `onboarding.get`'s answer changed (since 1.22.0): the new answer, after a configuration apply or reload, a provider connected or disconnected, or a model becoming available or not |
| `provider.auth.completed` | A sign-in whose redirect the daemon caught itself ended (since 1.49.0): `provider_id`, and the `account` or the `error` |

A background call in `session.background.list` and `background.changed` is
`{ job, tool, tool_call_id, display?, started_at, detached_at, by, agent_task? }`:
the job ID, the tool's name as the model called it, the call it came from,
its display argument, when the call started and when it moved to the
background, and who moved it (`model` or `user`). `agent_task: true` (since
1.40.0) marks an ACP agent's own command still running after its call ended:
`job` is its terminal, and `session.background.stop` refuses it, since only
the agent can stop it; since 1.111.0 `session.background.delete` takes it off
the list without stopping it. The list lives in the daemon, so it
never shows a call a daemon restart killed. `background.changed` reaches only
connections subscribed to the session; one that falls behind gets every
subscribed session's list again. Changes within 250 ms of the first go as one
notification, and a list that ends as it was last sent sends none.

### Daemon-wide changes

`catalog.changed`, `session.changed`, `mcp.changed`, `runtime.changed`, `plugin.changed`, `machine.changed`, `memory.changed`, `asset.changed`, `share.changed`, `star.changed`, `project.changed`, `cron.changed`, `webhook.changed`, `forward.changed`, `notification.changed`, and `onboarding.changed` reach every connection
from its handshake on, whether or not it subscribed to any session, so each
client sharing a daemon stays current with what the others do. Clients ignore
notification methods they do not know.

`session.changed` carries one change, tagged by `change`:

| `change` | Fields | Sent when |
|---|---|---|
| `upserted` | `session` (`SessionMeta`) | A session, root or delegated, is created, first persisted, or reverted, or its status, title, attachments, delegated attachments, project, what it waits on (`waiting_on`), what waits for the user in it or below it (`needs_you`, since 1.101.0), what waits for its model (`queue`, since 3.1.0), when it last got input from the user or direct parent (`last_incoming_message`, since 3.2.0), or whether it is unread (`unread`, since 1.51.0) change |
| `removed` | `session_id` | A revert deleted a delegated session, or `session.delete` deleted a session of a tree; the connection's subscription to it has ended |
| `approvals_changed` | `root_session_id`, `session_id` | An approval in any session of the tree was requested, escalated, decided, or cancelled; `approval.list` for the root shows the result |
| `permission_mode_changed` | `root_session_id`, `mode`, `changed_by` | `session.permission.set_mode` changed the tree's mode; `changed_by` is the caller's origin |
| `resync` | none | This connection fell more than 256 changes behind and missed some; refetch `session.list`, approvals, and permission modes |

The permission mode is runtime-only and has no event, so `permission_mode_changed`
is the only way other clients learn of a change.

`catalog.changed` notifications form a chain through `previous_revision`. A
connection that falls more than 64 notifications behind receives one with a
null `previous_revision`, the current snapshot, and the reason `resync`; a
client that holds a different revision refetches `catalog.get` rather
than trusting either. A status `mcp.changed` is an empty object;
bursts coalesce into one notification, and a client refetches `mcp.server.list`.
`runtime.changed` and `plugin.changed` work the same way for
`runtime.list` and `plugin.list`, `machine.changed` for
`machine.list` and `runtime.list`, `memory.changed` for
`memory.list`, `asset.changed` for `asset.list` and `asset.get`,
`project.changed` for `project.list`, `cron.changed`
for `cron.list`, `webhook.changed` for `webhook.list`, and
`notification.changed` for `notification.get`.

### Connection failures

When an MCP server fails to connect, or drops and does not reconnect, and when
a runtime instance fails to start, the daemon sends one notification for it
with a `failures` list to each connection subscribed (`event.subscribe`) to a
session that uses it. Each entry names the affected `session_ids` among that
connection's subscriptions:

| Notification | `failures` entry |
|---|---|
| `mcp.changed` | `runtime_id` hosting the server (`global` for top-level `[mcp]`), `workspace` of the hosting instance when its runtime has one, `server`, `reason`, `session_ids` |
| `runtime.changed` | `runtime_id`, `capability`, `workspace` when the capability takes one, `reason`, `session_ids` |

Subscribing to a session also sends the failures that already affect it, so a
client that opens a session after its servers failed still learns why their
tools are missing. Failures are live notifications, not session events; the
TUI shows each as an error row in every named session it displays.
`failures` is omitted when empty.

### MCP servers

`mcp.server.list` returns the servers of every runtime: the global runtime's
top-level `[mcp]` servers first, then those each running coding runtime
instance hosts, from its `[runtimes.<id>]` table in the daemon's
configuration, a dial-in runtime's included (since runtime protocol 1.10.0;
an older dial-in runtime hosts `[runtimes.local.mcp]` of its own machine). Each entry has the hosting
`runtime_id`, the hosting instance's `workspace` (absent for `global`),
`name`, `source`, `definition`, `state`, `tool_count`, `message`, and
`auth_in_progress`. Since 1.36.0 it also has `server_tools`: every tool the
server lists, by the server's own name (what `include_tools` and
`exclude_tools` match) and in its order, as `{ name, filtered }`, with
`filtered: true` (omitted when false) for a tool its filters left out;
absent while the server has listed nothing and from a runtime older than
runtime protocol 1.9.0. `source` is `user_file` (the daemon's `config.toml`),
`runtime` (a global server changed in the running daemon only), or, since
1.12.0, `machine`: defined on the hosting runtime's machine (an older
dial-in runtime's own servers), which the
daemon does not read, so its `definition` is empty (no `command` or `url`).
`source` is an open enum; a 1.11 client reads `machine` as `runtime`. Before
1.12.0 a dial-in runtime's own servers were left out of the list. Since
1.13.0 an entry of a runtime other than `global` may carry `scope`,
`runtime` or `workspace` (an open enum; an unknown value reads as
`workspace`; see [scope](../extend/mcp.md#scope-one-per-workspace-or-one-per-runtime)):
a `runtime` server is one process its runtime shares across its
workspaces, listed once without a `workspace`; a `workspace` server is
listed for each instance that hosts it, with the instance's `workspace`,
and, while no instance of a connected runtime hosts it, once without one,
`disconnected` with the message "starts when a workspace opens".
`state` is `connected`, `connecting`, `reconnecting`,
`failed`, `needs_auth`, `disabled`, `disconnected`, or (since 1.85.0) `stopped`, a server no session wants (see [MCP](../extend/mcp.md#connection-lifecycle)). A `reconnecting` server
dropped and is being restarted: its tools stay published and calls fail with
the `runtime_unavailable` failure code until it reconnects or, after every
attempt failed, becomes `failed` and its tools are dropped (see
[MCP](../extend/mcp.md#connection-lifecycle)). The `mcp.server.*` mutations
act on the global runtime's servers, or, since 1.37.0, with `runtime_id`,
on another runtime's (see [Runtime tables](#runtime-tables)); `mcp.auth.*`
act on the global runtime's. `mcp.server.reconnect
{ name, runtime_id?, workspace? }` reconnects a server of any runtime and
waits for the attempt: without `runtime_id` (or with `global`) a top-level
server, otherwise the one the instance of `runtime_id` at `workspace` hosts,
as `mcp.server.list` names them; without `workspace`, a runtime-scoped
server of `runtime_id` (a waiting workspace-scoped one fails: it starts with
a workspace).

### Runtime tables

Since 1.37.0 clients change a runtime's `[runtimes.<id>]` table in the
daemon's `config.toml`: its MCP servers with the `mcp.server.*` mutations
and a `runtime_id` other than `global`, and its ACP agent declarations
with `runtimes.agents.*`. Each change is one configuration edit, written
and applied as `config.apply` writes (it fails `config_conflict` when the
file changed meanwhile), and a connected runtime gets it at once (runtime
protocol 1.10.0, `runtime/settings_changed`). A runtime server's
`definition` carries `scope` (`runtime` or `workspace`), which a `global`
server refuses. A server another dial-in runtime of an older cookie defines
on its own machine (`source: machine`) is not in the file and cannot be
changed.

- **`mcp.server.rename`** moves the server's table in one edit. A `global`
  server changed in the running daemon only, without `mcp.server.persist`,
  is refused, and a `global` server's OAuth sign-in does not follow its new
  name.
- **Agents every runtime offers.** Since 1.43.0, `runtimes.agents.*` with
  `runtime_id` `global` change the top-level `[acp.agents]` table: the ACP
  agents every runtime but `global` offers, each run on the runtime's
  machine. A runtime's own declaration of the same key replaces it there,
  with another command or `enabled = false` to leave it off; removing that
  one offers every runtime's again. A `global` declaration is `available`
  while some runtime runs it. Before 1.43.0 a daemon refuses `global`.
- **`runtime.agent.list`** returns each declaration's `agent` (its key and
  the ID of the agent it offers), `definition`, `available` (the runtime
  reported it and a session that attaches the runtime can run it now), and
  `documents`: the agent documents that run it, the one of its own ID and
  the templates whose `acp.agent` names it, as `config.read` paths.
- **`runtime.agent.rename`** moves the declaration. When no other runtime
  declares the old key, the same edit moves `agents/<agent>.md` to
  `agents/<new_agent>.md` (`moved`); templates whose `acp.agent` names the
  old key are not rewritten, and `stale_templates` lists them. Sessions keep
  the agent ID they recorded.
- **`runtime.agent.delete`** leaves the agent's documents in place.

The shared client maps these to `ClientDelivery` variants (`Live`, replay
deliveries, `PluginEvent`, `RuntimeChanged`, `RecoveryFailed`), so a UI
consumes one ordered stream and never parses raw JSON-RPC frames.

Tool display comes from `tool_call_progress` and `tool_call_terminated`
events; retained output is read through its artifact references. Raw tool
output is not streamed to clients.

`text_delta`, `reasoning_delta`, and `tool_call_progress` are live-only:
`event.subscription` delivers them as `transient` messages carrying the
durable `after_seq` they follow instead of a sequence of their own, and they
are never stored or replayed. `model_output_started` durably marks where each
streamed part began. See
[live-only stream output](events.md#live-only-stream-output).

The MCP OAuth callback runs on the client, so a daemon reached through a
tunnel or on another machine can still be authorized from the client's
browser. `mcp.auth.begin` requires `redirect_uri`, where the browser lands:
the client's own loopback callback, plain `http` to a loopback IP literal or
`localhost` (`http://127.0.0.1:<port>/<path>`), or, since 1.11.0, an `https`
address such as the web client's own page with `?oauth=callback`. Any path
and query are allowed; user info and fragments are refused. Before 1.11.0
the daemon accepts only loopback IP literals with a port and no query, so a
client offers an `https` redirect only to a 1.11 daemon. With dynamic client
registration the daemon registers a client for the redirect of each flow
(as `native` for a loopback redirect, `web` for an `https` one); a configured
`client_id` is used as is, and its authorization server must allow the
redirect. The client then sends the browser's redirect to
`mcp.auth.complete { server, callback_url }`; the daemon keeps the PKCE
verifier, exchanges the code, and stores the tokens, which never cross the
connection. A `callback_url` that is not a redirect to the pending
`redirect_uri` (its scheme, host, port, path, and every query parameter of
its own) with a `code` or `error` parameter is rejected and leaves the flow
waiting. Any other completion, including a `state` mismatch, ends it. A
`begin` with the pending `redirect_uri` returns the same authorization URL;
one with a different `redirect_uri` replaces the pending flow.

A client can configure permissions before a session exists.
`session.create` accepts an optional `permission_mode` for the new tree and
optional `permission_rules`, which are validated like any overlay (no duplicate
action, runtime selector, and pattern, at most 256, and no runtime selector on
`message`) before the session is created and committed as
its first `session_permission_overlay_set` event, so the first run already sees
them. `session.permission.preview { selection, rules }` returns the effective
permissions such a session would have, computed from the selection's frozen
agent policy exactly as `session.permission.get` computes them for a live
session.

Since 3.3.0, effective rules authored by the approval agent have source
`approval_agent` and `reviewer: { approval_id, reason }`. Clearing such a rule
uses the same `session.permission.clear` as an owner session rule. Suggestion
presets are `{ key: { action, runtime?, resource }, enabled }`. A request with
matching presets carries `constraints.suggested_session_rules` in order, the
narrowest first, fixed to the request's machine where applicable. Pass
`session_rule: { action, runtime?, resource }` with an eligible `approve_once`
to save the chosen allow rule atomically with the response. The action and
resource may differ from the pending call; the rule may not change machine
scope. A rejected, stale, or invalid response does not save a rule.

### Tool groups and skills

Since 1.82.0 (`docs/site/specs/session-tool-groups.md`). A `ToolExposure`
is `{ tool_groups?, skills? }`: `tool_groups` a list of
`{ selector, state, from_project? }`, where `selector` is a
`ToolGroupSelector` string (`coding`, `coding@labpc`, `mcp:exa`,
`mcp:playwright@local`, `plugin:browser`) and `state` is `on`, `deferred`,
or `off`; `skills` a list of `{ skill, state, from_project? }`, where
`skill` is a skill name and `state` is `on` or `off`. Each list holds at
most 256 rules, one per selector or name. A session's and a project's
exposure take exact selectors and names only; a pattern (`*`, `?`) or a
fixed group (`artifacts`, `background`, `loader`, `tool_search`, `skills`)
is refused, as is any other invalid rule, with the engine's error.

- **`session.create`** takes an optional `exposure`, recorded as the
  session's first `session_tool_exposure_set`; without one, a project's
  defaults' are copied.
- **`session.tools.get { session_id }`** returns `groups`, `skills`, and
  `exposure`, the session's own choices. Each group is one group on one
  runtime: its exact `selector`, `kind` (`builtin`, `mcp`, or `plugin`),
  `name`, `runtime` (absent for the base layer, `global`, and top-level
  MCP servers), `attachment`, `summary`, `state`, the `layer` that decided
  it (`default`, `agent`, `project`, or `session`), `below` and
  `below_layer` (what the layers under the session's choice give: what a
  reset returns to), `hidden_by_permissions` when the rules hide every
  tool of it, its `tools` by the names the model sees, and a
  `token_estimate` of its definitions sent up front. The defaults' state
  is `on` or `deferred` as the deferral defaults say. Fixed groups and the
  loader are not listed. Each skill has its `name`, `description`,
  `source`, `attachment` for a project skill, `state`, `layer`, `below`,
  `below_layer`, and `shadowed` when a skill of the same name wins.
- **`session.tools.set { session_id, exposure }`** replaces the session's
  choices whole and returns what `session.tools.get` would. It takes
  effect from the session's next request. The appended
  `session_tool_exposure_set` reaches every client with the session open.
- **`runtimes.groups { runtime_id, capability?, workspace? }`** (since
  1.84.0) says what a runtime capability brings, for a card of a runtime
  no session uses yet: `groups` (each `selector`, `kind`, `name`,
  `summary`, `tools`, `token_estimate`, and `default`, `on` or
  `deferred`) and project `skills` (`name`, `description`, `source`).
  `live` when an instance runs at the workspace (`~` is expanded against
  the runtime's home); otherwise what the daemon kept the last time one
  ran there, with `as_of`, or at its latest workspace, with `seen_at` and
  no skills; `known: false` for a runtime that never ran. The daemon keeps
  them in `runtime_groups.json` in its data root, refreshed at most once a
  minute while sessions use an instance, the 16 latest workspaces per
  capability.

Background jobs report through the `tool { tool_call_id }` producer owner (the
completion report of a job a tool call started, such as a `bash` call with
`background: true`), and `producer_message_accepted` may carry
`retained_output` naming the job's captured output artifacts.

Tool output that fits its preview is stored only in the result's output:
`RetainedToolStream.reference` and `sha256` are absent for such a stream, and
`RetainedToolOutput.reference` is absent when no stream needed an artifact.
`RetainedToolStream.dropped_bytes` is present when output past the 128 MiB
capture limit was not retained. A result always carries its whole
`display`: the ranges of `output` a session log stores display text as
([Events](events.md)) never reach clients.

Session metadata includes additive `skipped_events` entries with the physical
sequence (or source line number when no sequence was readable) and a safe reason.
An empty array means the event log loaded without skipped records. Optional-field
degradations remain available to the engine as load diagnostics but are not
reported as skipped events.

See [Events](events.md) for event payloads and durability semantics.
