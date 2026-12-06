# Architecture

This page is the contributor's view of Cookie Agent: how the Rust workspace's
fifteen crates implement the pieces the [Concepts](concepts/daemon.md) pages
describe. The daemon, the `engine` crate served by the `server` crate, owns provider
connections, sessions, agents, model execution, permissions, memory, and
persistence. Runtimes provide its tools over the runtime protocol. Clients, the
terminal UI, the web page, and the CLI, reach it over the client protocol,
JSON-RPC on a WebSocket or an in-memory stream. The client, plugin, and
runtime protocols and session history are versioned with semver and frozen at
their major; see [Compatibility](reference/compatibility.md).

## Process model

The `cookie` binary (`crates/cookie_agent`) is a thin composition root. The
[command reference](clients/cli.md#command-reference) lists every subcommand
and option; in outline:

| Command | Behavior |
|---|---|
| *(none)* | Open the TUI on the daemon `[server]` describes on this machine when one answers; otherwise start an in-process daemon and open the TUI over an in-memory stream. `--standalone` never looks for one |
| `run [options] <prompt>` | Run one prompt headlessly through the local engine |
| `daemon [--port \| --listen] [--tls-cert --tls-key]` | Run only the daemon, listening on `ws://127.0.0.1:7419/ws` by default; `--port 0` picks an ephemeral port |
| `attach [--url] [--token]` | Attach the TUI to an existing daemon WebSocket |
| `web [--url] [--token] [--open]` | Print (or open) the daemon's web page with its token in the fragment |
| `connect [provider_id]` | Interactive durable managed-provider connection (TTY only) |
| `disconnect [provider_id]` | Interactive durable managed-provider disconnection (TTY only) |
| `runtime serve --stdio \| --daemon [url]` | Serve this machine's coding runtime to a daemon, as a template starts it or by dialing in |
| `mcp list` | List the MCP servers of every runtime with their state and hosting runtime |
| `mcp auth <server>` | Start OAuth authorization for a remote MCP server |
| `config edit [path]`, `config set <key> <value>`, `config unset <key>`, `config remove <path>`, `config reload`, `config status` | Read and change the daemon's `config.toml` and agent documents; see [config.toml](engine/configuration.md#changes-while-the-daemon-runs) |
| `machine list`, `rename`, `assign`, `unassign`, `merge`, `forget` | List and regroup the machines the daemon's runtimes run on |
| `memory list`, `edit`, `rm` | List, edit, and delete the daemon's memories |
| `sessions upgrade` | Move the session store to this build's layout and convert stored sessions to its history format, without a daemon |

The daemon authenticates every WebSocket with a bearer token kept in
`[server] token` of `config.toml`, which it writes at its first start when
there is none. `attach`, `web`, `connect`, `disconnect`, `mcp`, `config`,
`machine`, `memory`, and `runtime serve --daemon` take the token from
`--token`, `COOKIE_DAEMON_TOKEN`, or the same configuration, and accept
`ws`/`wss` URLs whose path is exactly `/ws`. Those that connect use the same shared protocol client as
the TUI, so the CLI keeps working even when built without the `tui` feature.

Tools run in *runtimes* (see the [runtimes specification](specs/runtimes.md)).
The daemon itself hosts the base layer and the global runtime (MCP servers,
plugins, and [memory](sessions/memory.md)). The `local` coding runtime, with `read`, `write`, `edit`, `bash`,
and `web_fetch` in the daemon's working directory, runs on a task of the daemon
process and is reached over the [runtime protocol](reference/runtime-protocol.md)
through an in-memory frame pair. A configured
[`[runtimes.<id>]`](runtimes/templates.md) template starts runtimes in child
processes (typically `cookie runtime serve --stdio` on another machine over
ssh) that speak the same protocol over stdio. A runtime can also dial in to the
daemon's `/runtime` WebSocket route, as `cookie runtime serve --daemon` does,
and a TUI attached to a daemon on another machine dials in its own directory
as `client_<host name>`. The daemon groups runtimes into machines by the
machine ID they report (`crates/engine/src/machines.rs`).

Any number of clients may attach to one daemon at once. Each sees every
session's events live, can submit input to any of them, and is told of the
others' changes (see [the protocol](reference/protocol.md#daemon-wide-changes)).
Plain `cookie` uses a daemon already listening at `[server]` on its machine
and otherwise keeps an in-process daemon private to its own TUI (see
[A daemon already running](daemon/persistent.md#a-daemon-already-running)). An
attached TUI that
loses its connection redials the daemon with backoff under the same client
identity, then rebuilds the viewed session from a full replay, which also
restores output that streamed while it was away. When the client gives up
recovering the viewed session's subscription, the TUI subscribes it afresh
after a short pause.

## Crate layering

The workspace is layered bottom-up by dependency:

```text
identity
  └─ protocol        (wire types + session layer: transports, client, serve)
       ├─ plugin_sdk
       ├─ client_state  (reducer and client policy; also builds for wasm32)
       │    ├─ tui      (never on the engine)
       │    └─ web      (browser client; wasm32, also compiles natively)
       ├─ runtime_api   (tool contract + runtime protocol; never on the engine)
       ├─ models
       │    ├─ engine_store  (also on config: sessions, event logs, projections)
       │    │    └─ engine_permissions  (also on config, runtime_api: the rules)
       │    ├─ engine_memory  (also on config, runtime_api: the memory folder)
       │    └─ config
       │         └─ mcp     (also on runtime_api; never on the engine)
       │              ├─ coding_runtime  (never on the engine)
       │              └─ engine  (also on the engine_* crates; enables mcp's `oauth` feature)
       │                   └─ server  (also on web_assets, the built page)
       └─ cookie_agent (binary: composes every layer)
```

The TUI deliberately sits beside the engine rather than above it: it speaks
only the protocol, receives an already-connected `Client`, and the
`cookie_agent` binary does the in-process wiring to `server`. Engine edits
therefore never rebuild the TUI library, and the two compile in parallel.
The TUI's own tests still drive a real `server` through a dev-dependency.

| Crate | Responsibility |
|---|---|
| `identity` | Strict shared identities: agent IDs, provider IDs, model keys, variants, wildcard patterns, revisions. The bottom of the stack with no `cookie_agent_*` dependencies. |
| `protocol` | The versioned wire contracts (semver per protocol, see [Compatibility](reference/compatibility.md)): RPC roots, events, session metadata, agent snapshots, JSON Schema bindings, the frame-level `Transport` trait, the in-memory `InProcessStream` pair, the runtime and plugin protocols' JSON-RPC `peer`, and shared setup-value parsing. It also builds for `wasm32-unknown-unknown`, where the stdio peer, `paths`, `StopSignals`, and the OAuth callback are left out. Re-exports `identity` and hosts the unified wire types. |
| `protocol_transport` | The client protocol's session layer over `protocol`'s wire types: the `ServerProtocol` trait, `ServerContext`, the `serve` loop, and the shared `Client`. The opt-in `websocket` feature adds the daemon client transport (`WebSocketTransport`, `Client::connect_websocket_with_token`, `validate_websocket_url`). The client side also builds for `wasm32-unknown-unknown`: there the server is left out, tasks and timers run on the browser's event loop, and `websocket` is the browser's `WebSocket` (`Client::connect_browser_websocket`, with the token in the handshake). A change here rebuilds only the crates that connect: `client_state`, `server`, `tui`, `web`, and `cookie_agent`. |
| `client_state` | The client state every client shares: `StateStore` and `SessionState`, reduced from stored and transient events (attribution, pending and queued lanes, approvals, goal, live tool display deltas), the runtime snapshot revision chain, model display names, and markdown kept renderer-neutral as source plus pulldown-cmark events per top-level block, parsed incrementally while text streams; a client keeps its own rendering of a block in that block's `RendererCache`. Also the client policy that is not rendering: the session subscription state machine (which returns the `events.subscribe` requests to send and takes their outcomes back), which trees stay subscribed, session ownership from `session.resume`, the debounced model-selection draft, the approval list, the permission-mode cycle, the complete content of cut blocks, the retry and redial waits, and the chunked upload. It also holds the rules both clients' panels share, which render nothing: permission, runtime and machine, MCP, provider, configuration, memory, and plugin rows and their requests, the credential projection a provider connect sends, tool header text, and producer and goal row labels. The client drives every timer. Depends only on `protocol` and plain crates, nothing renders, and it builds for `wasm32-unknown-unknown`. |
| `plugin_sdk` | Official Rust SDK for out-of-process plugins, on the protocol crate's JSON-RPC peer: handler registration, tools over the runtime protocol's tool messages, interception hooks, event and bus handlers, and producers. |
| `models` | Dynamic provider/model runtime: models.dev catalog, family recipe registry, provider store, Oven adapters, compiled model manifests. Re-exports the capability wire types from `protocol`. |
| `config` | Strict runtime configuration and Markdown agent documents from the user layer, with secret zeroization; also the `SKILL.md` parser and project skill discovery that coding runtimes use. Re-exports `AgentMode`, `PermissionAction`, `PermissionEffect`, `PermissionRule`, and `AgentDocumentSource` from `protocol`. |
| `runtime_api` | The contract between the engine and the tools it runs: `ToolProvider`, `ToolSpec`, prepared calls, preparation and execution contexts, progress, the traits through which the engine provides output capture and artifact retention, the detach point through which a background-capable tool says when it may be backgrounded, runtime identity (`ToolOrigin`, `RuntimeInfo`, `WorkspaceContext`), tool attachment validation, and the `AGENTS.md` lookup. It re-exports the [runtime protocol](reference/runtime-protocol.md)'s wire types (`protocol`) and the symmetric JSON-RPC peer both ends run with a newline-delimited stdio transport (`rpc`), which live in the protocol crate so the plugin SDK shares them, and holds `RuntimeConnector`, which starts a runtime for a requested workspace and returns its transport with a bounded `DiagnosticTail` of what it writes outside the protocol. Depends on `protocol` only. |
| `mcp` | The MCP client (`cookie_agent_mcp`): an `McpRegistry` per runtime that connects its servers eagerly over stdio or Streamable HTTP, publishes their tools as `<server>_<tool>` with descriptions that name their server, maps result media to attachments, reconnects dropped servers with the shared reconnect policy, and reports status and failures to subscribers and an `McpObserver`. The `oauth` feature, which only the engine enables, adds OAuth for remote servers and the `mcp-oauth.json` credential store. Depends on `runtime_api` and `config`, never on the engine. |
| `engine_store` | The engine's storage layer (`cookie_agent_engine_store`): session directories and their `events.jsonl` logs, the projections folded from them (sessions, goals and producer messages, delegations, usage and pricing), lazy tree loads, the session-log converters (`events/convert`), and tree ownership locks. It knows nothing of runs or runtimes; where it needs the engine (a tree load's products, the ACP sessions a fork leaves behind) the engine passes a hook. Depends on `protocol`, `models`, `config`, and `identity`. |
| `engine_permissions` | Permission evaluation (`cookie_agent_engine_permissions`): agent and session rules, mode and memory defaults, their merge into one ordered list, runtime selectors, the approval store of tree grants, and prepared-operation identities. Pure rules over protocol types and session projections; the engine's `runtime/permission_api.rs` serves them to clients. Depends on `engine_store`, `runtime_api`, `config`, and `protocol`. |
| `engine_memory` | The memory folder (`cookie_agent_engine_memory`): its advisory lock and first-start defaults, memory URLs, the file format and revisions, limits, reads, listings and changes, search, the similar-memory check, and the snapshot a session's model sees. The engine's memory tools and runtime glue use it. Depends on `protocol`, `models`, `config`, `identity`, and `runtime_api`. |
| `engine` | Session actors, run loops, permissions, approvals, delegation, compaction, internal agents, the base layer tools (delegation: `delegate_subagent`, `read_subagent_result`; messaging: `send_message`; `skill`; goals; `read_artifact`; `stop_background`), background calls (`runtime/background_tasks.rs`), subagent reports (`runtime/delegation/reports.rs`), and the runtime registry with the runtime protocol client (`runtimes::remote`), the child-process connector of configured templates (`runtimes::process`), instance reconnects, and the global runtime's `McpRegistry` with the TUI's runtime-layer MCP edits and their write-back (`config_store`). Its `runtime/` module reads by capability: the run loop, tool execution, admission, and compaction at the top, and `acp/`, `approval/`, `artifacts/`, `cron/`, `delegation/`, `machines/`, `memory/`, `messaging/`, `official/`, and `sessions/` beside them. |
| `coding_runtime` | The coding runtime: its `read`, `write`, `edit`, `bash`, and `web_fetch` tools, working in the runtime's workspace, the global runtime's fallback `web_fetch`, and the runtime protocol server (`server::serve`) that answers a daemon with them, the workspace's project skills, and its `AGENTS.md`, plus the in-process connector the daemon's `local` runtime uses and `server::serve_stdio`, which `cookie runtime serve --stdio` runs. The server hosts its template's MCP servers with an `McpRegistry` without OAuth. Depends on `runtime_api`, `mcp`, and `config` (the skill parser), never on the engine. |
| `server` | The `ServerProtocol` implementation over `Engine`, the axum WebSocket accept path for clients (`/ws`), dial-in runtimes (`/runtime`), and the web page, with TLS (`load_tls`), `Server::connect_in_process`, and token generation and the ready line. Server side only. |
| `web` | The browser client: a Leptos page rendered client-side, built with Trunk and styled with Tailwind, over `protocol`'s browser transport and `client_state`, with the TUI's features (see [Web](clients/web.md)), and a web app manifest and network-only service worker that make it installable as an app. Compiles natively too, so the workspace builds without the wasm target; its native tests cover the pure logic, and headless-Firefox scenarios (`scripts/test-web-page.sh`) cover the page against a real daemon. Not published. |
| `web_assets` | The built page (`scripts/build-web.sh` writes `crates/web_assets/bundle/`), embedded at compile time for `server` to serve, with a content type, cache rule, and `ETag` per file; a placeholder page when no bundle was built. |
| `tui` | ratatui terminal client: composer, transcript, approvals, sessions, provider connect flow, rendering and highlighting the shared markdown. Keeps its state in `client_state` and runs over a `protocol::Client` it is handed. |
| `cookie_agent` | CLI and composition root wiring every crate together, `cookie runtime serve`, which serves a coding runtime to a daemon over stdio or by dialing in, and `cookie sessions upgrade`, which converts session history to this build's format. The only binary. |

### Type unification

The refactor consolidated shared wire types in `protocol`:

- **Unified:** `config` re-exports `AgentMode`, `PermissionAction`,
  `PermissionEffect`, `PermissionRule`, and `AgentDocumentSource` from
  `protocol`; `models` re-exports `Modality`, `MediaKind`, `MimeType`,
  `MediaCapability`, `ReplayCapability`, `CancellationCapability`, `FiniteF32`,
  and `ReasoningEffort` from `protocol`.
- **Deliberately separate:** `Sha256Digest`, `ModelCapabilities`, `ToolChoice`,
  `RequestDefaults`, `ResolvedRequestDefaults`, and `ProviderOptions` stay
  `models`-side. Their decoding is intentionally more lenient so compiled model
  state and manifests written by earlier versions keep loading.

## Client/server protocol flow

The session layer lives in the `protocol_transport` crate so every frontend
shares one implementation of the protocol mechanics.

### Transport

`protocol::Transport` is a frame-level channel: `send(MessageFrame)` /
`recv() -> Option<MessageFrame>`, with `MessageFrame` a `Text` string, the
`Bytes` of received JSON text, or a `Value`. It has no JSON-RPC semantics. The `protocol` crate also provides
`InProcessStream` (an in-memory mpsc pair used by the local frontend and
tests), and `protocol_transport`, behind its `websocket` feature,
`WebSocketTransport` (tokio-tungstenite, used by the TUI, the CLI, and dial-in
runtimes to reach a daemon) natively and `BrowserWebSocketTransport` (the
browser's `WebSocket`, used by the web page) on `wasm32`. The `server` crate's axum WebSocket accept path implements
`MessageStream` (the `Transport` alias) server-side.

### Server side

`protocol_transport::ServerProtocol` is the server contract: one async method per RPC
method plus `connected` and `subscribe_events` (which receives a
`ServerContext`). The `server` crate implements it in `service/routes.rs`,
delegating every call to `Engine`.

`protocol_transport::serve` drives one complete server-side session over a `Transport`:

- **Handshake gating.** Every request before a valid `handshake` is rejected with
  `-32003` (a connection that has not authenticated) or `-32001`; a handshake
  of a compatible version is answered with `ServerHello`, then `connected` is
  invoked on the implementation. The
  handshake's client identity fixes the connection's origin, which
  `ServerContext::client_origin` hands to every mutating method.
- **Request dispatch.** Incoming requests are correlated by JSON-RPC id and
  dispatched to the `ServerProtocol` implementation; `runtime.snapshot.get`,
  `provider.connect`, and `provider.disconnect` additionally require a request id.
- **Notification demux.** `ServerContext::notify` queues one JSON-RPC
  notification per connection; the session loop interleaves it with incoming
  frames. The server implementation uses this for `runtime.changed`, event
  tails, and plugin bus events.
- **Shutdown.** A per-connection cancellation token ends the loop and drops
  outstanding state.

### Client side

The shared concrete `protocol_transport::Client` runs over any `Transport`. A connection task owns the stream and
handles:

- **Request/response correlation** by id, with a bounded command queue and a
  sole ordered delivery channel.
- **Notification demux** into `ClientDelivery` variants: live
  `events.subscription`, `events.plugin`, `runtime.changed`, and the
  daemon-wide change notifications (`sessions.changed`, `runtimes.changed`,
  `mcp.changed`, `background.changed`, `plugins.changed`, `machines.changed`,
  `memory.changed`).
- **Replay and gap recovery.** `events.subscribe` runs a cursor replay that is
  injected into the delivery stream before buffered live notifications; a
  recovery worker re-subscribes with backoff and emits `RecoveryFailed` when it
  exhausts its attempts. Replays are fetched in pages, and the connection task
  holds the pages until the final one so the UI still sees one replay. Each
  page must be answered within 5 seconds of its request being written; time
  spent in the client's own queue does not count. A replay runs to completion
  even if the caller stops waiting for it.
- **Sensitive-frame wiping.** `provider.connect` and other secret-bearing calls
  serialize into a zeroizing buffer that is wiped on dispatch or cancellation.
- **Shutdown** via a cancellation token that fails outstanding calls with
  `ClientError::Closed`.

Connections are made with `Client::connect_stream` over any transport,
`Client::connect_websocket_with_token` (the `websocket` feature), or
`Server::connect_in_process` in the `server` crate. The TUI, the web page, and
the CLI use this same `protocol::Client` directly, with `client_state` above it
for the TUI and the web page; there is no per-frontend wrapper.

Each `events.subscribe` costs a paged replay and replaces the connection's live
tail for that session, so the TUI subscribes a session at most once per
connection while that subscription is healthy. Opening, reselecting, or watching
a session it already follows live only switches the view. What replays a
session again is a recovery, reopening a foreign read-only snapshot (which has
no tail to keep it current), a session adopted after a snapshot subscription
(which needs its first live tail), and a new connection.

## Configuration and layering

The `config` crate reads built-in defaults and one optional authored layer, the
user layer:

```text
~/.cookie-agent/config.toml
~/.cookie-agent/agents/<agent-id>.md
~/.cookie-agent/agents/<preset>/<agent-id>.md
```

There is no workspace configuration layer: `<cwd>/.cookie-agent/config.toml`
and `<cwd>/.cookie-agent/agents/` are never opened. The working directory is
the local coding runtime's workspace and only contributes context, `AGENTS.md`
files and project skills. Unknown keys, leftover schema/version fields, wrong
types, and malformed values are rejected without migration or silent ignores.
The TUI additionally reads an independent `~/.cookie-agent/tui.toml`.

See [Configuration](engine/configuration.md) and the
[configuration reference](engine/configuration.md) for every key.

## Provider and model runtime

`crates/models` owns the full dynamic provider pipeline:

1. **Catalog.** The daemon starts from the validated catalog cache, or the
   bundled bootstrap (its size and digest are pinned and checked by tests) when
   there is none, without waiting on the network. It then refreshes the fixed
   models.dev catalog (`https://models.dev/catalog.json`) in the background: once
   right away, then hourly, with an ETag, accepting gzip (the 64 MiB cap
   applies to the decoded body). A `304 Not Modified` rewrites only the
   cache metadata and reuses the catalog already parsed in memory while the
   on-disk metadata still names the same body revision, and models are
   recompiled only when the catalog revision or availability changes. A new
   body is installed by atomically replacing the body and then the metadata
   that names its SHA-256 revision; a pair torn by a crash fails validation,
   so startup falls back to the bootstrap and the next refresh repairs it. A
   refresh that would replace a cache validated within the last seven days
   with fewer than half of its usable models is refused: the cache stays in
   use, marked stale with a `catalog_model_loss_rejected` error. Catalog
   selection is network, cache, or bootstrap.
2. **Family registry.** A code-owned recipe registry (schema 1) maps the catalog's
   npm package names to protocol families: OpenAI, OpenAI-compatible chat,
   Anthropic, Google, Vertex, Bedrock, Azure, and Cohere. Each recipe declares a
   default endpoint, allowed authentication methods, and credential shapes.
3. **Compiler.** `DynamicCompiler` compiles managed catalog rows (with optional
   authored overrides) and authored custom providers into
   `CompiledDynamicModel` entries with concrete endpoints, validated setup,
   authentication, capabilities, request defaults, and variants.
4. **Executable adapters.** The Oven crates (`oven-sdk`, `oven-sdk-openai`,
   `oven-sdk-anthropic`, `oven-sdk-google`, `oven-sdk-google-vertex`,
   `oven-sdk-bedrock`, `oven-sdk-azure`, `oven-sdk-cohere`, and the
   `reqwest` HTTP transport) provide normalized language-model
   implementations. The `models` crate selects the adapter for each compiled
   model and freezes it into user manifests.
5. **Provider store.** Managed connections live in a global per-user provider
   store (`~/.cookie-agent/providers/store-v3.json`) and are shared
   across workspaces. Credentials are checked on first use, not at connect time.

Each accepted run freezes its model bindings against the runtime it was admitted
with and keeps that runtime in memory until it ends, so configuration, catalog,
or store changes cannot change a run's model behavior midway. Nothing is
persisted beyond the run's events, which record the bindings as a description
of what ran. A later turn resolves afresh and best-effort: a history-derived
selection whose agent, model, or variant is gone falls back to the default
agent (`primary`, else the first root-runnable one) or the agent's default
model, while earlier turns keep showing what they actually used.

Local selection/pricing identity is distinct from the effective provider wire
model ID. Model and variant overrides resolve before execution; frozen bindings
retain the selected wire ID and endpoint. Concrete SDK constructors provide
their own request and capture attribution, including unauthenticated OpenAI
Chat; no attribution-rewriting wrapper is used.

History reconstruction validates saved provenance against its original turn,
then leaves block eligibility to the target codec. Standard supported blocks
are not restricted by source provider, header, or model fingerprints. Encrypted
reasoning requires equal known effective wire model IDs and target support;
required continuation evidence survives persistence so missing native state
cannot silently normalize away. Integrity markers alone do not establish a
required continuation. Native-compaction scopes are a separate contract. See
[Providers](extend/providers.md#replay-and-cancellation) for operational effects.

## Engine

`crates/engine` runs one actor per session. Actors serialize all mutations to a
session and drive the run loop:

- **Run loop.** Each run walks the agent's model fallback chain. The frozen
  `model_retry` policy defaults to three retries (four total attempts) for
  ordinary retryable failures and five retries (six total attempts) for overload
  errors or retryable HTTP 429/503 responses. Zero disables retries for a class;
  a negative count retries indefinitely. Both classes use
  exponential backoff from one second and 25% jitter. The configurable local
  ceiling defaults to 60 seconds; a longer provider `Retry-After` may exceed it
  without a cap, while remaining promptly cancellable. Every failed attempt
  emits `attempt_abandoned`, which is visible in the TUI. When its budget is
  exhausted, the loop advances to the next fallback and emits
  `model_fallback`; the fallback position is sticky. Before each
  request the loop compacts when the latest turn's reported usage reaches the
  threshold (see [Compaction](sessions/compaction.md)).
- **Permissions.** Every prepared tool call is matched against one merged
  rule list per run, the daemon's defaults, the agent document's rules, and
  the session overlay's (see [Permissions](extend/agents.md#permissions)):
  the most specific matching rule wins, and unmatched checks ask.
  Tool visibility reads the same list: a tool is advertised to the model only
  when its action has an `allow` or `ask` rule in it. The
  permission pipeline is stateless; approvals and tree grants live in an
  in-memory `ApprovalStore` rebuilt from durable events.
- **Approvals.** The approval reviewer (the `approval` internal agent)
  decides asks in the three `auto_approve` modes; its escalations go to the
  user, reject automatically, or approve once automatically according to the
  mode, and a failed review (`internal_agent_failed`) is never approved for
  the user. Each session has one append-only reviewer conversation
  (`crates/engine/src/runtime/approval/context.rs`): the session's labelled
  user messages, the agent's tool calls with their outcomes, users'
  decisions, the root's `AGENTS.md`, the reviewer's earlier verdicts, and a
  request block per call, bounded by budgets and restarted as a new epoch
  when it outgrows the reviewer's window. It is kept in the reviewer's own
  log, a hidden child session in the session's folder
  (`reviewer/events.jsonl`, `crates/engine_store/src/session/reviewer.rs`)
  that no listing or client reads: each turn is stored as it was sent, and
  a review reads the session's log only after the previous review's cut. Each request ends with a rolling cache marker whose lifetime is
  `[approval] cache_ttl`. `ask` skips the reviewer, and `yolo` approves
  immediately. A doom-loop guard rejects repeated identical approvals. The
  tree's permission mode is recorded in the root's log
  (`permission_mode_set`).
- **Tool layers and runtimes.** The engine composes each session's tool list
  from the base layer and the session's runtime attachments
  (`crates/engine/src/runtimes`; see the
  [runtimes specification](specs/runtimes.md)):
  - the *base layer*: the daemon's own orchestration tools (delegation,
    `send_message`, `skill`, goals, `read_artifact`), which the engine
    implements and registers itself when it opens
    (`crates/engine/src/base_tools`). It has no workspace and every session
    has it.
  - *runtime instances*, started from *templates* by a registry that keeps one
    instance per (runtime ID, canonical workspace) and shares it with every
    session attached to it. The built-in templates are `global` (top-level MCP
    servers, plugins, the memory tools, and a `web_fetch` that is only a
    fallback; no workspace)
    and `local` (kind `coding`: `read`, `write`, `edit`, `bash`, and
    `web_fetch` in the daemon's working directory, and the
    `[runtimes.local.mcp]` servers). A coding runtime hosts its template's
    MCP servers itself, on its own machine: it connects them before it
    answers `runtime/initialize`, declares their tools next to its built-in
    ones, and reports their status (`mcp/changed`). Both instances start with
    the daemon (`Engine::open_async`). Each configured `[runtimes.<id>]`
    adds a protocol template whose `ProcessConnector` runs the template's
    command (`runtimes/process.rs`); its instances start when a session
    needs them and are keyed by the canonical workspace the runtime reports,
    never by a path the daemon resolved. The global runtime is called
    in-process. `local` and the configured runtimes run behind the
    [runtime protocol](reference/runtime-protocol.md): a protocol template
    starts an instance with a `RuntimeConnector` and initializes it, and the
    client publishes the tools it declared, proxies preparation and
    execution, routes its progress into the daemon's output capture, retains
    the media it sends, and hands `tool/detachable` to the call's detach
    point. When a protocol connection is lost, calls in flight, backgrounded
    ones included, fail with `runtime_unavailable`;
    the instance reconnects (1 s, 2 s, 4 s) with its tools still published,
    and a restart revives it under a new generation. When every attempt
    fails it becomes failed and its tools are dropped.
  - *attachments*: a session records the instances it uses with
    `runtime_attached` and `runtime_detached` events. New sessions attach
    `global` and `local`; a log with neither event reads the same way. Each
    attachment has a session-unique name, the name its instance reports
    (`local_<workspace basename>`, sanitized to `[a-z0-9_]` and capped at 32
    bytes, for a coding runtime), suffixed `_2`, `_3`, ... on a clash.
  - *connections*: everything a session uses is connected before its first
    run. The global runtime's MCP servers connect eagerly when the daemon
    starts, and the first run waits for those attempts; a coding runtime's
    servers have finished theirs when its instance starts. Creating or
    opening a session starts its attached instances and retries the failed
    MCP servers of every attached instance (`mcp/reconnect` for a coding
    runtime); its next run waits for them. A connected MCP server that drops
    is restarted by the shared reconnect policy
    (`cookie_agent_runtime_api::reconnect`: three attempts after 1 s, 2 s,
    and 4 s) in the runtime that hosts it; meanwhile its tools stay published
    and calls fail fast with `runtime_unavailable`, and when every attempt
    fails its tools are dropped. Connect failures, exhausted reconnects, and
    failed instance starts are broadcast by the runtime registry and the MCP
    hub, which merges the global runtime's servers with those coding
    runtimes report; the server turns them into `mcp.changed` and
    `runtimes.changed` notifications that name the affected sessions each
    connection subscribes to.

  Every published tool records which layer or attachment offers it, and the
  instance generation it came from. Preparation, permission decisions, and
  visibility use that runtime's workspace: a tool without one never matches a
  `${workspace_dir}` rule or a rule for a relative path, and its operations
  digest the runtime ID instead of a path. Names are recomputed every model
  turn: a name offered by one source is published bare; when several runtime
  tools offer one name, or a runtime tool takes a base-layer name, each runtime
  tool is published as `<attachment>_<name>` (the base tool keeps its name); a
  `fallback` tool is hidden whenever a regular tool offers its name, so the
  global `web_fetch` only appears without a coding runtime; and a published name
  longer than 64 bytes is dropped with a diagnostic. A call to a published name
  runs on its attachment under the runtime's own name for the tool, and fails
  as `operation_changed` when that attachment, instance, or declaration
  changed since publication. The daemon's working directory itself only
  locates the session store and stamps each session's `cwd_identity`.
- **Tool dispatch.** Calls from one committed model turn are prepared and
  started in model order, then all permission decisions and serialized approval
  prompts resolve before execution begins. Tools explicitly marked parallel are
  dispatched together without a fan-out limit; exclusive tools run sequentially
  after that set. Prepared serialization keys still prevent conflicting
  mutations from overlapping. Terminal events commit as calls finish.
- **Delegation.** The `delegate_subagent` tool reserves a child session by
  appending lifecycle events to the parent session, then runs the target
  subagent with an inherited model suffix. Each session is assigned a short,
  tree-unique handle (`<agent_type>_<8 hex>`) recorded on its creation event,
  and the model-facing delegation tools accept that handle interchangeably with
  the full session UUID. Depth and concurrency limits come from `delegation`
  configuration.
- **Internal agents.** The approval, context-compaction, and session-title
  agents run with no tools and a strict text-only output contract, normally on
  the parent run's model via `${parent_model}`. See
  [Internal agents](extend/agents.md#internal-agents).

## Sessions and persistence

Sessions are append-only event logs. A new session exists only in memory until
its first user message, when its directory, `events.jsonl`, and `metadata`
cache are published atomically while its ownership lock is held. Revert
truncates the log after its target, closes whatever the cut left open, and
deletes the subagent sessions the removed delegations created; live
subscribers get a `rewound` notification. Fork copies a persisted prefix under
a new session ID.

### Session storage layout

Session data lives under the user data directory in one store for the whole
daemon, whatever directory it was started in (layout version 3,
[session storage v3](specs/session-storage-v3.md)):

```text
~/.cookie-agent/
  providers/store-v3.json          # durable managed connections
  catalog/                         # validated models.dev cache
  unread.json                      # the unread root sessions
  pinned.json                      # the pinned root sessions
  sessions/
    layout.json                    # {"version":3,"history_format":2,"build":…,"pending":[]}
    activity/<yyyy-mm>.jsonl       # list entries of root sessions, by month written
    runtime-revisions.jsonl        # runtime revision index
    <yyyy-mm>/                     # UTC month of the root's UUIDv7 id
      <root-session-id>/
        metadata                   # derived session cache
        events.jsonl               # append-only root log
        grant-invalidations.jsonl  # this tree's grant invalidation journal
        owner.lock                 # Unix in-directory lock for the whole tree
        blobs/                     # this root's tree's artifacts and the large values of its logs
        subagents/
          index.json               # child-summary cache, {"version":1,...}
          <child-session-id>/      # metadata, events.jsonl — no lock file
      <root-session-id>.owner.lock # Windows sidecar, also for the whole tree
```

A root's folder follows from its id, so resolving one needs no lookup, and it
never moves: a session resumed months later stays in its creation month. A
child is filed under its root whatever its own month; an unknown child is
found by checking each root's `subagents/<id>/` from the child's month
backwards, which almost always stops in the first month. A root whose id is
not a UUIDv7, which this build never creates, is found in whichever month
folder holds it.

`layout.json` is written last, durably, by the migration from an older
layout; a daemon refuses a store whose layout version or history format is
newer than it knows, naming the build it needs. The migration runs once,
before the daemon accepts connections: it moves every root folder of every
work-dir folder the version 2 layout kept (`sessions/<hash>-<name>/`) into its
month, one tree at a time so a crash leaves each tree old or done, converts
logs of an older history format on the way, writes the activity journals from
each root's `metadata`, and merges the work-dir folders' runtime revision
indexes. A tree that cannot move (another process holds it, or a log does not
convert) stays where it was, is listed in `pending` with the error, named in
the startup log and the configuration diagnostics, and retried at every
start; it is not listed until it moves.

A store whose `layout.json` records an older history format converts every
tree in its month folders the same way, where it is, under the tree's lock:
each tree's artifacts move to `blobs/`, the blobs its logs' large values
move to are written and synced, then each converted log and its `metadata`,
and only then does each original step aside
([History formats](reference/events.md#history-formats)). The marker records
the new format after the last tree, so a start a crash cut short converts
again, finding the trees it finished current. A tree that does not convert
(another process holds it, or a log is damaged) stays as it was, listed in
`pending` and retried at every start; it stays listed, and is read through
an in-memory conversion. Before converting, the start checks that the disk
has room for the logs it converts (`statvfs` on Unix,
`GetDiskFreeSpaceExW` on Windows) and refuses with the space it needs. The
originals go to `sessions/.backup-v2/`, deleted once the marker is written.

Directories and files are created private (`0o700` / `0o600` on Unix).

### Listing from activity journals, and lazy trees

Opening a store reads `layout.json` and lists `sessions/` itself, and nothing
of any session. Listing root sessions reads the activity journals instead of
every root's `metadata`: each `activity/<yyyy-mm>.jsonl` gets a root's list
entry (its `SessionMeta`) when the root is first published, when its title,
project, status, held state, attachments, or goal change, when it is reverted
or forked, and when a root with later events leaves memory, and a tombstone
when it is deleted; never for every event. A listing reads them newest month
first: within a file a session's last line wins, a newer month wins over an
older one, and a tombstone hides the session. The first entry of a month
compacts the previous month's journal to each session's last line; older
journals are not written again. The current and the previous month stay in
memory, read again only when another process appended to them. A root this
process holds in memory answers from its projection, so a listed
`last_activity` trails only a root that is not open.

A listing with a window (`session.list`'s `active_since` and `before`) reads
only the months the window reaches and also lists every root that is unread
or whose tree is busy, reading such a root's own `metadata` when no journal
it read names it. Everything else
about a tree — its children, usage, delegations, and grants — is read when the
tree is first used (see [Tree-local sessions](specs/tree-local-sessions.md)).
`subagents/index.json` carries each child's `SessionSummary` and terminal run
statuses for that tree only. It is a cache: a missing, corrupt, or stale entry
simply means the children are unknown until the tree is loaded, and `metadata`
remains authoritative per session.

When a root first comes into use — resume, open for mutation, fork source, tree
or child access — the root and every descendant are read and folded exactly
once in a single bulk pass. That pass assembles the tree, harvests the artifact
digests the tree references, and produces the tree's delegation-registry,
approval-grant, and goal-producer records; nothing produces them for a tree
that was never used. The children then leave the pass
without ever entering residency, so residency caps and janitor pressure are
unaffected; a child that actually runs becomes resident through the ordinary
write path and later evicts like any other session.

### Artifacts

Tool output is content-addressed under a digest-named file, and every artifact
belongs to exactly one tree: output written by a root or one of its descendants
lands in that root's `blobs/`, which also holds the large values of the
tree's logs (history format 2). A tree no conversion reached yet, held by
another process, is read from its `artifacts/`, where trees kept them
before. A session reads only its own tree's artifacts, so a `read_artifact` digest naming content another tree stored does not
resolve there. `read_artifact` therefore needs no permission rule: it is a
base-layer tool that declares no permission, always published and always
allowed.
A fork of a root hard-links every artifact its history references — and the
streams a named-stream manifest lists — into the new tree before the fork is
published, so it never depends on its source; a link that fails fails the fork. Collection is therefore per tree
and needs nothing from any other tree. It runs only on revert: a digest the
reverted events referenced is unlinked unless the tree's remaining root or
child logs still reference it, and the sweep is skipped while the tree runs or
a capture is publishing. Other orphans stay until the tree is deleted.

### Delegation and ownership

Delegation reservations, child publication, run start/attachment, and terminal
state use the parent session's `events.jsonl`. The engine projects a tree's
records during that tree's single load pass, root log included, and rebuilds
only that tree's registry entries; opening the engine projects nothing.
The reservation fingerprint is recomputed from the replayed request, child
agent snapshot, selected model suffix, and staged-skill provenance; a mismatch
rejects recovery. A background delegation the durable facts leave nonterminal is
recovered by adopting the child, whose own reconciliation terminalizes the run
that died with the previous process; the completion monitor then releases the
parent's slot and promotes whatever was queued behind it. A delegation event skipped by best-effort reading is absent
from the recovery projection and appears in the session's skipped-event
diagnostics, while other delegations continue to load.

Multiple cookie processes may share this project data directory. Ownership is
per root session tree, not per session: one `owner.lock`
guards a root and every delegated session filed under it, and the process that
locks it is the only writer anywhere inside that root's directory. It retains
the lock until process exit, including while every session in the tree is
evicted from memory. On Unix the lock is `<root-dir>/owner.lock`; on Windows it
is the adjacent `<root-session-id>.owner.lock` sidecar, so its open handle does
not prevent directory renames. Children have no lock file of their own in
either layout, and locks an older build wrote under `subagents/` are ignored
and swept away by the tree's load pass. New-root and fork publication acquire
the Windows sidecar derived from the final directory path before renaming the
temporary directory; publishing a child takes no lock, because its tree is
already held. Session discovery ignores the sidecar because it scans only
directories. Reading a root's `metadata` takes no lock, which is safe
because every rewrite of that cache stages a sibling temporary and publishes it
with a replacement that keeps the name resolvable throughout: `rename` on Unix,
and a superseding POSIX rename on Windows.

One tree lock does not make a whole tree writable. Opening a session for
mutation resolves its root and attempts that root's lock — which is where an
adoption reached through a child starts — and then adopts the session itself:
success enters a non-writable adoption state, reconciles only that session's
interrupted work, and then publishes ownership. Taking the tree through a child
therefore does not reconcile the root; the root reconciles when it is first
written, through its own adoption, which needs no second lock. A session is
writable only once its tree is held by this process *and* the session was
created here or adopted here.
Adoption also schedules delegation recovery for the session's tree, and a resume
waits — bounded, a few seconds — for that recovery to settle before it returns,
so background-delegation capacity never reads transiently over-counted; if the
bound expires the resume still succeeds and recovery finishes in the background.
A clean shutdown is the other half of that contract: it cancels its in-flight
runs and then waits, under its own bound, for those run tasks to record
`RunCancelled` while the actors and the store are still up. Only a crash, or a
task still wedged when that bound expires and is aborted, leaves a run for the
next startup to repair as interrupted by daemon restart.
Reconciliation failure revokes the tree's write capability for that session and,
when the failed adoption is the only thing holding the tree, releases the tree
lock so a later attempt can retry. Because one authority serves the whole tree,
dropping it invalidates every log in the tree at once: a retained event-log
projection cannot append after its store drops ownership. A live foreign owner
produces `session is owned by another cookie process` for every session in its
tree. Classification failures fail closed as foreign-owned.

Foreign sessions remain inspectable as read-only snapshots. The TUI disables
input for them and refreshes the snapshot when reopened; there is no live event
tail. Forking a foreign *root* is allowed because the fork is a new root with a
tree and lock of its own; forking a delegated session publishes into its
source's tree and therefore needs that tree's lock, taking it when it is free
and failing as foreign-owned when it is not. Grants and grant invalidations
committed by another process become
visible after restart. Concurrent MCP configuration edits remain last-writer
wins. An ownership failure is the registry error `session_owned_elsewhere`.

The data directory must be on a local filesystem with correct `flock` or
`LockFileEx` semantics. NFS-class and other network filesystems are unsupported
for this directory because they cannot guarantee single-writer ownership.

Legacy project-level `delegations.jsonl` files are ignored. In-flight
delegations that existed only in that pre-release journal are not recovered;
their child directories remain ordinary sessions available for inspection.

### Event bus

The durable session append path publishes raw events to independent bounded
plugin streams only after the JSONL append and projection publication complete.
These streams are best-effort observers and never participate in consistency or
backpressure. The non-durable engine bus accepts plugin sources as
`EngineEvent::PluginEvent`; it fans out to RPC frontends and other subscribed
plugins with session identity but without replay or cursor semantics. RPC fan-out
is connection-local and requires a successful event subscription for that session. A plugin
never receives its own bus events.

Plugin diagnostics use a mutex-protected coalescing counter rather than a
message queue. Producers only increment a normalized key and wake a periodic
flusher; detailed message cardinality is capped and excess keys use exact
per-session/plugin/kind overflow counters. Appends and shutdown draining have
deadlines, with incomplete drains surfaced on plugin status before the flusher
is aborted. Plugin
publish contexts are expiring one-shot grants activated at outbound delivery,
so a token cannot be replayed or retargeted to another session.

See [Plugins](extend/plugins.md) for installation and configuration, and
[Plugin development](development/plugins.md) for SDK and extension-protocol
details.

## Protocol surface

The wire protocol is unchanged by the session-layer refactor: JSON-RPC 2.0 over
an authenticated WebSocket at `/ws`, client protocol 1 (a client of another
major is refused; the exact version is in
[Protocol](reference/protocol.md)), `handshake` first.
Discovery is a single `runtime.snapshot.get` call that returns one coherent
catalog view with one opaque revision. Session events stream through `events.subscribe`
and plugin bus events through `events.plugin`. Raw tool output is not streamed
to clients: displays come from live-only `tool_call_progress` and durable
terminal events, and retained output is read back through artifacts.

What moved is where the mechanics live: handshake, request/response
correlation, notification demux, replay/gap recovery, and shutdown are now
implemented once in the `protocol_transport` crate and shared by the server, the TUI, and
the CLI.

See [Protocol](reference/protocol.md), [Events](reference/events.md), and
[Schemas](reference/schemas.md) for the wire details.
