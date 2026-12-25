# Models and context

How model requests retry, what goes into them, and how a session's context
is kept within the model's window. How tables inherit and when a change
applies is on [config.toml](configuration.md); the models themselves are on
[Providers](../extend/providers.md) and
[Default models](configuration.md#default-models).

## Model retry [model_retry] {#model_retry}

Retries on the current model before the engine advances through its
fallback chain. Complete `config.toml` using the defaults:

```toml
[model_retry]
standard_retries = 3
overload_retries = 5
backoff_ceiling_ms = 60000
```

Values count retries after the initial attempt. Zero disables retries for
that class, while any negative value retries indefinitely until the request
succeeds or the run is cancelled.

| Key | Type | Default | Description |
|---|---|---|---|
| `standard_retries` | integer | `3` | Retry budget for ordinary retryable model errors: one initial attempt plus three retries gives up to four total attempts by default. |
| `overload_retries` | integer | `5` | Separate retry budget for overload errors and retryable HTTP 429/503 responses. |
| `backoff_ceiling_ms` | integer | `60000` | Positive local ceiling, in milliseconds, for exponential backoff after jitter. |

Retries use exponential backoff from one second with 25% jitter, clamped to
`backoff_ceiling_ms` and a positive minimum of one millisecond. A provider
`Retry-After` is authoritative when longer and may exceed that local ceiling.
Cancellation still interrupts the wait. A failure mid-stream counts too; the
partial output is discarded and the request is rebuilt from committed
history.

OpenAI sometimes refuses a request with only "Request blocked." and accepts
the same conversation when it is sent again. Cookie Agent retries that refusal
under `standard_retries`, at most twice. Other invalid requests are not
retried.

Internal agents (the approval reviewer, compaction, and titles) retry their
models under the same budgets, within each model's `limits.timeout_ms`: a
retry whose wait would end past that timeout falls back instead, so a
negative budget there is bounded too. See
[internal agents](../extend/agents.md#internal-agents).

## Model diagnostics [model_diagnostics] {#model_diagnostics}

```toml
[model_diagnostics]
capture_failed_requests = true  # default: false
```

The event log records model error summaries and replay warnings without
capturing request bodies. Enable this option temporarily when you need the
exact encoded body Cookie Agent tried to send for a failed native agent attempt. This
also works for provider errors returned before streaming starts. It does not
capture ACP agent traffic, maintenance or internal-agent requests, user
cancellations, successful requests, or attempts that fail before there is an
encoded body to send.

On the daemon machine, look in `model-error-requests/` under the Cookie Agent
data directory (normally `~/.cookie-agent/`). The file is `<attempt_id>.json`,
using the attempt ID in `attempt_abandoned`. It contains only the encoded
request body, not HTTP headers or the URL. **The body can still contain
private prompts, code, tool results, and credentials included in that
content.** These files are private local diagnostics, not session artifacts
or downloads. Cookie Agent skips bodies over 1 MiB rather than writing a
partial file, keeps at most 16 captures, and prunes files at 24 hours on the
next write, at daemon startup, or during its 15-minute cleanup checks.
Turning capture off stops new files; existing ones still expire normally.
Capture is best-effort and does not change the result of the run.

## Request headers [headers] {#headers}

Complete `config.toml` to add a header and delete a shipped one:

```toml
[headers]
x-client-name = "workspace-agent"
x-session-affinity = ""
```

This key accepts a map of header names to string values. Unlike the other
tables, it merges with the shipped headers by name: an omitted name
inherits and an empty value deletes it. Invalid names, values, forbidden
headers, or limits fail loading. See
[environment interpolation](configuration.md#environment-interpolation) for
templates.

Global request headers are merged with provider, model, and variant `headers`
tables. Names are case-insensitive and later values win:

`shipped defaults -> global -> provider -> model or variant`

An empty value deletes an inherited header. Each authored table and each merged
result is limited to 64 entries, 128 bytes per name, 8192 bytes per value, and
64 KiB in aggregate. The shipped lowest-priority layer is:

| Header | Value |
|---|---|
| `user-agent` | `cookie-agent/<build version>` |
| `x-session-id` | `${session_id}` |
| `x-session-affinity` | `${session_id}` |
| `x-opencode-session` | `${session_id}`; OpenCode Zen/Go pins a session to one upstream with it |
| `x-session-parent-id` | `${parent_session_id}`; omitted for root sessions |
| `session-id` | `${session_id}`; the ChatGPT sign-in route keys prompt-cache affinity on it |
| `thread-id` | `${session_id}`; sent beside `session-id`, as Codex sends it |

`${session_id}` and `${parent_session_id}` are expanded for each request.
Header values, interpolated ones included, are sent in plain text; don't
put secrets in headers other than the auth headers below.

Transport-owned headers (`host`, `content-length`, `transfer-encoding`,
`connection`, `proxy-authorization`) and protocol-owned headers (`content-type`,
`accept`, `anthropic-version`, `anthropic-beta`, and every `x-amz-*` name) are
forbidden at every level. Auth-owned headers (`authorization`, `x-api-key`,
`api-key`, `cookie`, `set-cookie`, `x-goog-api-key`) and `user-agent` are allowed.
If any auth-owned header is configured, caller headers take precedence and the
adapter does not inject its typed authentication header.

## Context compaction [context_compaction] {#context_compaction}

When and how a session's history is reduced to a checkpoint; how
compaction works is on [Compaction](../sessions/compaction.md). Native
compaction has no setting here: it runs beside the summary on every
Responses model unless the model sets `compaction = "unsupported"` (see
[native compaction](../sessions/compaction.md#native-provider-compaction)).
Complete `config.toml` using the defaults:

```toml
[context_compaction]
auto = true
trigger = { percent = 70 }
max_summary_bytes = 262144
keep_recent_tokens = 16384

[context_compaction.cache_expiry]
mode = "off"
slack = "5m"
fallback_ttl = "30m"
min_tokens = 40000
min_cost_usd = 0.0
```

For fixed headroom, replace `trigger` with `{ buffer_tokens = 33000 }`.

| Key | Type | Default | Description |
|---|---|---|---|
| `auto` | boolean | `true` | Compact automatically when the [trigger](../sessions/compaction.md#the-trigger-threshold) is reached. Manual `/compact` and the compaction a context-length failure forces still work when `false`. |
| `trigger` | inline table | `{ percent = 70 }` | `{ percent = N }` triggers at `N%` of the model's input budget, `N` from 1 through 99. `{ buffer_tokens = N }` triggers at the input budget less a positive `N`, saturating at zero. The input budget is the model's input limit when it declares one, otherwise its context limit less `min(output cap, 32000, context / 2)`. |
| `buffer_tokens` | integer | unset | The same as `trigger = { buffer_tokens = N }`. Must be greater than zero and cannot be set together with `trigger`. |
| `max_summary_bytes` | integer | `262144` (256 KiB) | The largest summary the internal `compaction` agent may return. Must be greater than zero and at most 2 MiB. |
| `keep_recent_tokens` | integer | `16384` | Tokens of recent messages kept word for word after the summary, at most a quarter of the input budget; `0` keeps none. See [recent-history selection](../sessions/compaction.md#what-happens-when-it-triggers). |

### Before the cache expires [context_compaction.cache_expiry] {#before-the-cache-expires}

Compacts an idle session shortly before its prompt cache expires, so the
next prompt caches a short context again instead of the whole conversation
(see [Compaction before the cache expires](../sessions/compaction.md#before-the-cache-expires)).
It belongs to `[context_compaction]`: an authored `[context_compaction]`
table resets it to its defaults unless it sets them too.

| Key | Type | Default | Description |
|---|---|---|---|
| `mode` | string | `"off"` | `"off"`; `"scheduled"`, only sessions a [scheduled job](../sessions/scheduling.md) wakes after their cache expires; or `"always"`, every idle session. |
| `slack` | duration string | `"5m"` | How long before expiry the compaction starts, at most a fifth of the cache's TTL: `min(slack, ttl / 5)`, so a ten-minute cache compacts two minutes before it expires. Must be positive. |
| `fallback_ttl` | duration string | `"30m"` | The TTL of a model whose TTL cookie neither sets nor is told: a provider's automatic caching, OpenAI-compatible endpoints, Gemini. A model's [`cache_ttl`](../extend/providers.md#managed-model-overrides) replaces it. Must be positive. |
| `min_tokens` | integer | `40000` | Compacts only a context of at least this many tokens (the latest turn's input plus output). `0` or less turns the floor off. |
| `min_cost_usd` | number | `0.0` | Compacts only a context whose caching again would cost at least this many dollars, at the model's cache-write rate or else its input rate. Models without prices never reach it. `0` or less turns the floor off. |

With both floors off, every idle session that meets the rest of the rule
compacts; with both on, reaching either one is enough. Durations take
`ms`, `s`, `m`, `h`, and `d` suffixes. A change applies from the
scheduler's next look, within a minute.

## Tool output [tool_output] {#tool_output}

How much of each tool output stream the model sees inline. Complete
`config.toml` using the defaults:

```toml
[tool_output]
max_lines = 500
max_bytes = 12800
head_lines = 100
tail_lines = 100
```

A stream within both `max_lines` and `max_bytes` is shown whole. A longer
one shows its first `head_lines` and last `tail_lines` lines, splitting
`max_bytes` between the two ends in the same ratio, around a marker such as
`[… 1340 lines omitted. Read more: read_artifact(artifact="<digest>", stream="stdout", offset=100)]`.
The marker counts bytes instead when no line break falls in the omitted
part; its `offset` is the 1-based number of the first line not fully shown.
The full output is kept (see
[retained tool output](../reference/tools.md#retained-tool-output)). `read`,
`read_artifact`, and `read_subagent_result` page themselves and are never
truncated; a `delegate_subagent` result follows
[`[subagent_output]`](#subagent_output) instead.

| Key | Type | Default | Description |
|---|---|---|---|
| `max_lines` | integer | `500` | Longest stream, in lines, shown whole. Must be greater than zero. |
| `max_bytes` | integer | `12800` | Longest stream, in bytes, shown whole. Must be greater than zero. |
| `head_lines` | integer | `100` | Lines kept from the start of a truncated stream. When omitted it is 100, capped at the rest of `max_lines` after `tail_lines`, or at half of `max_lines` (rounded up) when both are omitted. |
| `tail_lines` | integer | `100` | Lines kept from the end of a truncated stream. When omitted it is 100, capped at the rest of `max_lines` after `head_lines`, or at half of `max_lines` (rounded down) when both are omitted. `head_lines + tail_lines` must be 1..=`max_lines`. |

## Subagent output [subagent_output] {#subagent_output}

The preview of a subagent's final message in the `delegate_subagent` result
and in the `<subagent_report>` each finished turn sends its parent.
Complete `config.toml` using the defaults:

```toml
[subagent_output]
max_lines = 100
max_bytes = 10240
head_lines = 20
tail_lines = 20
```

It truncates the way [`[tool_output]`](#tool_output) does, around a marker
such as
`[… 200 lines omitted. Read more: read_subagent_result(subagent="explore_1a2b3c4d", offset=21)]`;
a report shown whole ends in `full output shown`. The preview is stored when
the turn reports, so changing these limits affects later reports only.

| Key | Type | Default | Description |
|---|---|---|---|
| `max_lines` | integer | `100` | Longest report, in lines, shown whole. Must be greater than zero. |
| `max_bytes` | integer | `10240` (10 KiB) | Longest report, in bytes, shown whole. Must be 1..=61440 so the stored preview fits its 64 KiB event bound. |
| `head_lines` | integer | `20` | Lines kept from the start of a truncated report. When omitted it is 20, capped at the rest of `max_lines` after `tail_lines`, or at half of `max_lines` (rounded up) when both are omitted. |
| `tail_lines` | integer | `20` | Lines kept from the end of a truncated report. When omitted it is 20, capped at the rest of `max_lines` after `head_lines`, or at half of `max_lines` (rounded down) when both are omitted. `head_lines + tail_lines` must be 1..=`max_lines`. |

## Deferred tools [deferred_tools] {#deferred_tools}

The tools of every built-in group `always_load` accepts are
[deferred](../reference/tools.md#deferred-tools). The model sees their names
in announcements and finds them with `tool_search` when it needs them: a
model that loads deferred tools loads them, and any other runs them with
`tool_call`. A deferred group's instructions, such as memory's, arrive with
its first load instead of in the system prompt. Complete `config.toml` to
send a group up front instead:

```toml
[deferred_tools]
always_load = ["memory"]
```

| Key | Type | Default | Description |
|---|---|---|---|
| `always_load` | array of strings | `[]` | Built-in groups sent up front: any of `agents`, `assets`, `cron`, `forwards`, `goal`, `memory`, `runtimes`, and `webhooks`, each at most once. Any other name fails. |

MCP servers and plugins have their own `always_load` keys: see
[MCP](../extend/mcp.md) and [plugins](../extend/plugins.md).

## AGENTS.md context [agent_md] {#agent_md}

Whether runs load [`AGENTS.md` files](../extend/agents.md#agentsmd-context)
into their context. Complete `config.toml` to turn it off:

```toml
[agent_md]
enabled = false
```

| Key | Type | Default | Description |
|---|---|---|---|
| `enabled` | boolean | `true` | Load `AGENTS.md` files into a run's context. An agent document's `agent_md: true` or `agent_md: false` overrides it for that agent. |

Repository-authored context is untrusted input, admitted whatever the
agent's read permissions are. Review it before running in an unfamiliar
workspace; see
[security boundaries](../daemon/security.md#agentsmd-context-files).

## Loop warning [loop_warning] {#loop_warning}

Complete `config.toml` to turn off repeated-tool-call warnings:

```toml
[loop_warning]
enabled = false
```

| Key | Type | Default | Description |
|---|---|---|---|
| `enabled` | boolean | `true` | Warn the model when it keeps repeating the same tool calls with identical results. Applies to root and delegated agent runs. |

A run counts as looping when its latest tool calls are at least three
consecutive copies of the same block of one to eight calls: same operations,
same outputs or errors. Changing output counts as progress, and user input
starts the count over. The engine then appends a `<system-reminder>` to the
latest successful result, telling the model how many times it has repeated
itself and to work from the results it already has. The warning repeats, with
a rising count, for as long as the loop continues. It never blocks a call or
stops the run. The TUI and the web client show the warning under the call's
output, as the model reads it.
