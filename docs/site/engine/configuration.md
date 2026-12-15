# config.toml

The engine reads `~/.cookie-agent/config.toml` over built-in defaults. The file
is not required; an empty file is valid. This complete example changes one
setting:

```toml
[model_retry]
standard_retries = 1
```

## Locations and inheritance

Configuration is the built-in defaults plus one optional authored layer, the
user layer in `~/.cookie-agent/`. Within it, `config.toml` and the `agents/`
directory are optional. There is no workspace layer: a
`<cwd>/.cookie-agent/config.toml` or `<cwd>/.cookie-agent/agents/` directory is
not a configuration source. In the daemon user layer only, the exact
`agents/AGENTS.md` and `agents/<preset>/AGENTS.md` names are reserved for
plain instructions rather than agent frontmatter. The workspace root still supplies [AGENTS.md context](../extend/agents.md#agentsmd-context)
and project [skills](../extend/skills.md), which are context, not configuration.

An authored settings table replaces the built-in table as a whole. Omitted
fields in it use defaults. For example, the snippet above leaves
`overload_retries` and `backoff_ceiling_ms` at their defaults. An omitted table
keeps the defaults unchanged. Global [headers](headers.md) are the
exception: names merge with the built-in headers and empty values delete them.
Model and variant sparse inheritance happens within one provider definition.

Agents are separate [Markdown documents](../extend/agents.md), your own in
`agents/` and the [official ones](../extend/agents.md#official-agents) the
daemon keeps in `official_agents/`; [skills](../extend/skills.md) have
their own discovery rules. The client loads [tui.toml](../tui/configuration.md)
independently.

## Accepted top-level keys

Every key is optional. Unknown keys, including removed top-level `pricing`, fail.

| Key | Canonical settings page |
|---|---|
| `default_model` | [Default models](#default-models): the model, or fallback list, agents reach as `${default_model}` |
| `small_model` | [Default models](#default-models): the model, or fallback list, agents reach as `${small_model}`, for subagents that carry out work |
| `utility_model` | [Default models](#default-models): the model, or fallback list, agents reach as `${utility_model}`, for the internal approval and title agents |
| `server` | [Server](server.md): where the daemon listens, its token, and the daemon clients on this machine use |
| `usage` | [Usage snapshots](#usage-snapshots): how often the persistent daemon saves usage aggregates |
| `tool_output` | [Tool Output](tool_output.md) |
| `subagent_output` | [Subagent Output](subagent_output.md) |
| `agent_md` | [AGENTS.md Context](agent_md.md) |
| `loop_warning` | [Loop Warning](loop_warning.md) |
| `approval` | [Approval](approval.md) |
| `model_retry` | [Model Retry](model_retry.md) |
| `model_diagnostics` | [Model Diagnostics](#model-diagnostics): opt-in capture of failed model request bodies |
| `restart_recovery` | [Restart Recovery](restart_recovery.md): `auto_resume`, whether sessions a daemon restart cut off resume on their own, and `scan_window`, how far back the startup scan looks for them |
| `sessions` | [Sessions](sessions.md): `archive`, when finished sessions and subagents are archived on their own |
| `context_compaction` | [Context Compaction](context_compaction.md) |
| `session_title` | [Session Title](session_title.md) |
| `delegation` | [Delegation](delegation.md) |
| `messaging` | [Agent Messaging](messaging.md) |
| `producers` | [External Producers](producers.md) |
| `memory` | [Memory](memory.md) |
| `cron` | [Cron Jobs](cron.md) |
| `deferred_tools` | [Deferred Tools](deferred_tools.md): built-in tool groups sent up front instead of deferred |
| `notifications` | [Push Notifications](notifications.md) |
| `shell_environment` | [Shell Environment](shell_environment.md): the environment runtimes start processes in |
| `processes` | [Processes](processes.md): each agent job in a systemd scope of its own, and a memory limit for them all |
| `acp` | [ACP Agents](acp.md) |
| `transfer` | [Transfers](transfer.md): `max_bytes`, the most one `transfer` call moves |
| `public` | [Public address](public.md): `url`, the public address share links and webhook URLs use, and `listen`, a port that serves only those paths |
| `share` | [Share links](share.md): `enabled` |
| `webhooks` | [Webhooks](webhooks.md): whether webhooks are accepted, body sizes, rate, failure, backlog, and history limits |
| `speech` | [Voice input](speech.md): the transcription backends the web client's microphone uses, a language and spelling hint, and the recording limits |
| `skills` | [Official skills](../extend/skills.md#official-skills): `official`, whether the daemon keeps the official skills up to date and offers them |
| `agents` | [Official agents](../extend/agents.md#official-agents): `official`, whether the daemon keeps the official agents up to date and offers them, and `default`, the agent new sessions start with |
| `headers` | [Request Header](headers.md) |
| `providers` | [Providers](../extend/providers.md) |
| `mcp` | [MCP](../extend/mcp.md): `servers`, and `idle_stop_after` (how long a server no session wants stays connected) |
| `plugins` | [Plugins](../extend/plugins.md) |
| `runtimes` | [Runtimes](../runtimes/templates.md) |

Every key above except `default_model`, `small_model`, and `utility_model`,
which are values, is a **top-level** table: write `[messaging]`, `[delegation]`,
and so on, never `[runtime.messaging]` or another nested spelling. Older docs
used the `[runtime.messaging]` form; a nested table such as that is an unknown
top-level field and fails strict validation.

## Default models

`default_model`, `small_model`, and `utility_model` name the models agent
documents reach as `${default_model}`, `${small_model}`, and
`${utility_model}`, so one edit retargets every agent that uses them. Each
is one entry or a fallback list of entries, in order. An entry is a model
key, which means the model's default variant, or a table
`{ model, variant }`; all three fields are optional, and unknown keys in the
table fail. Being top-level values, they go before the first table:

```toml
default_model = [
  { model = "anthropic/claude-opus-5-5", variant = "high" },
  "openai/gpt-6",                                   # when Opus is unavailable
]
small_model   = { model = "deepseek/deepseek-flash", variant = "max" }
utility_model = [{ model = "${small_model}", variant = "off" }, "openai/gpt-6-luna"]

[model_retry]
standard_retries = 1
```

A list holds 1 to 32 entries and names each model or field once; a list of
one is the same as the entry alone. An entry's `model` may also be another
field's variable, `${default_model}`, `${small_model}`, or
`${utility_model}`, which stands for that field's models in its place. A
field that reaches itself through the fields it names fails to load
(`model fields refer to each other in a cycle: `default_model` →
`small_model` → `default_model``); a field named but unset adds no model and
is reported as below. A model reached twice keeps its first place.

A `variant` beside a variable applies to each of that field's models that
has no variant of its own and has a variant of that name; the others keep
theirs, or their default variant. With the example above, `utility_model`
runs DeepSeek Flash on `max`, the variant `small_model` gives it, and
`openai/gpt-6-luna` on its default variant. An agent entry such as
`{ model: "${default_model}", variant: "low" }` follows the same rule.

Agents fall back through a field's models as through the rest of their
[`models` chain](../extend/agents.md#models): the first available one runs,
and the next ones take over when it fails.

The [official agents](../extend/agents.md#official-agents) use them in tiers:

| Field | Official agents on it |
|---|---|
| `default_model` | the root agent, `primary` |
| `small_model` | the subagents `worker` and `explore`; to fall back to `default_model`, list `"${default_model}"` after its model |
| `utility_model` | the internal `approval` and `title` agents, then the session's own model; an ACP session's approval reviewer |

The variant chosen for `utility_model` is the approval reviewer's effort.
Reasoning output dominates what each review costs, and the reviewer's
prompt cache reduces only the input side, so a low variant keeps reviews
cheap ([the reviewer's cache](approval.md#the-reviewers-cache)).

`utility_model` was called `small_model` until client protocol 1.56.0, when
`small_model` became the working subagents' model. A `small_model` written
for approvals and titles still loads, and then runs the subagents: rename it
to `utility_model`.

Only the keys' grammar and the fields' references are checked when the
file loads. Whether a model is
available is a runtime matter: a model whose provider is disconnected loads
fine, and the agent entries naming it are skipped until it is available
again. See [agents](../extend/agents.md#models) for how documents use them
and [onboarding](../quickstart.md) for setting them from a client.

## Model diagnostics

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

## Usage snapshots

Only the persistent daemon collects dashboard usage. Set how often it saves
changed usage aggregates to `usage.json` in the daemon's data folder:

```toml
[usage]
snapshot_interval = "1m"
```

The default is `"1m"` (one minute). Use a quoted nonnegative integer with an
`ms`, `s`, `m`, `h`, or `d` suffix; for example, `"1h"` saves hourly. The
persistent daemon also saves pending changes on normal shutdown. Use `"0s"`
(or `"0"`) to collect in memory only: the daemon does not open an existing
snapshot or write one, even on shutdown. An existing snapshot is left untouched.

This setting is read at daemon startup. The ephemeral daemon ignores it and
neither collects dashboard usage nor opens a snapshot.

## Changes while the daemon runs

The daemon reads `config.toml` and the agent documents when it starts. Clients
read them with `config.read` and change them with `config.apply`: a set of
whole-document puts and deletes and single-key `set` edits of `config.toml`,
checked against the revision and fingerprints the client read, validated
whole, written, and applied together (see the
[protocol reference](../reference/protocol.md)). After editing the files by
hand, reload them with `config.reload`. A configuration that fails validation
is not applied: the daemon keeps running on the one it has and reports the
error. Applying a configuration does this:

| Part | When it takes effect |
|---|---|
| `default_model`, `small_model`, `utility_model` | At once for new sessions and explicit model picks: the agents are recompiled, and every entry naming them follows. A session that exists keeps the model and fallback chain it was running on, unless that model is gone |
| `skills` | `official = false` stops refreshing at once; whether the official skills are offered follows at the next start |
| `agents` | At once: `official = false` stops refreshing and leaves the official agents out; `default` is the agent the next new session starts with |
| `tool_output`, `subagent_output`, `agent_md`, `loop_warning`, `approval`, `model_retry`, `restart_recovery`, `sessions`, `context_compaction`, `session_title`, `delegation`, `messaging`, `producers`, `memory`, `cron`, `notifications`, `share`, `webhooks`, `public.url` | At once, from each setting's next use; a run keeps the result limits, retry policy, and delegation depth it started with |
| Agent documents and presets | At once for new runs; a run in progress keeps its agent, and its delegated children resolve against the agents it started with. A session that exists keeps the model and fallback chain it was running on when an agent's `models` change |
| `model_diagnostics` | At once for new attempts; turning capture off also prevents in-flight attempts from saving a body |
| `providers`, `headers` | At once: models are recompiled |
| `mcp` | At once: changed servers restart, removed ones stop; servers added or changed at runtime (`/mcp`) stay on top |
| `tool_output` for runtime instances | When an instance next starts or reconnects |
| `server.session_idle_eviction_after` | At once, from the next check of idle sessions |
| `runtimes.<id>.mcp`, `runtimes.<id>.acp` | At once, for a connected runtime: added servers and agents start, removed ones stop, changed ones restart (see [Runtime templates](../runtimes/templates.md)) |
| `processes`, `runtimes.<id>.processes` | At once, for the processes each connected runtime starts afterwards; the slice's memory limit is set again (see [Processes](processes.md)) |
| `shell_environment`, `runtimes.<id>.shell_environment` | At once: each connected runtime captures again, and processes it starts afterwards get the new environment; a reload captures again even when nothing changed (see [Shell Environment](shell_environment.md)) |
| `server` (its other keys), `public.listen`, `plugins`, a template's `command`, `env`, and timeouts | Only after the daemon restarts; the reload reports them as needing a restart, and a client can restart the daemon (see [Restarting the daemon](../daemon/persistent.md#restarting-the-daemon)) |
| `usage.snapshot_interval` | Only after the persistent daemon restarts; changing it is reported as needing a daemon restart |

Skills are not reloaded.

### Editing from a client

In the TUI, `/config` lists `config.toml`, the shared agents, and each preset
with its agents. Enter opens the selected document in `$VISUAL` (else
`$EDITOR`, else `vi`, or on Windows `code --wait` when VS Code is on `PATH`,
else Notepad); saving and quitting applies it. A document the daemon
refuses, because the result does not validate, is not applied: the panel shows
why and marks the document *not applied*, and Enter reopens your text to fix
it. `n` creates an agent document (`agents/<id>.md`, or
`agents/<preset>/<id>.md` with a preset selected) from a template, `d` deletes
the selected agent after a `y`, and `r` reloads hand edits. The status pane
shows when the files differ from the applied configuration, why the last
reload failed, and what needs a restart. The text travels over the protocol,
so this works against a daemon on another machine.

From a terminal, `cookie config` does the same against the daemon that
`--url` and `--token` (or `[server]` in this machine's `config.toml`) name:

```sh
cookie config edit                      # config.toml in $VISUAL or $EDITOR
cookie config edit agents/reviewer.md   # a new document starts from a template
cookie config set loop_warning.enabled false
cookie config set 'providers."custom.x".base_url' https://llm.example/v1
cookie config unset model_retry
cookie config remove agents/reviewer.md
cookie config reload                    # after editing the files by hand
cookie config status
```

`set` takes a dotted key with TOML quoting and a TOML value; a value that is
not TOML, such as a bare URL, is a string. It edits only that key, keeping the
rest of the file and its comments. `edit` asks to edit again when the daemon
refuses the result.

## State kept beside the configuration

Some files in the data folder are what the daemon learned, not configuration:
they are not validated as authored files, and an unreadable one counts as empty
and is written again. `native-compaction.json` is the record of providers the
daemon stopped attempting [native compaction](../sessions/compaction.md#the-provider-record)
for, one entry per provider ID:

```json
{
  "providers": {
    "my-gateway": {
      "state": "unsupported",
      "since": "2026-10-24T12:00:00Z",
      "reason": "the compact endpoint answered HTTP 404",
      "config_digest": "sha256:…"
    }
  }
}
```

`state` is `unsupported` or `rejects_windows`. An entry expires 7 days after
`since`, and is dropped when the provider's configuration no longer matches
`config_digest`. Delete the file, or an entry, to try native compaction again.
The daemon writes the file through a temporary file and a rename.

`deferred-tools.json` is the record of models that refused
[deferred tools](../reference/tools.md#deferred-tools), one entry per
`provider/model`, each with `since`, `reason`, and `config_digest`:

```json
{
  "models": {
    "my-gateway/claude-opus-4-6": {
      "since": "2026-10-27T12:00:00Z",
      "reason": "a request with deferred tools was refused (HTTP 400)",
      "config_digest": "sha256:…"
    }
  }
}
```

A recorded model reaches its deferred tools through `tool_search` and
`tool_call`, as a model that cannot load them does. An entry expires 7 days after
`since`, and is dropped when the model's provider configuration, or the
deferral support it is compiled with, no longer matches `config_digest`.
Delete the file, or an entry, to try deferral again. `cookie config`, the
TUI's `/config`, and the web client's settings list both records' entries as
notes.

## Strictness and limits

Every authored file is parsed strictly. Unknown keys, leftover `schema` or
`schema_version` keys, wrong types, and malformed content are hard errors with an
actionable path, key, and line where available. No authored-file migrations or
unknown-field ignores exist. Decoded values that hold secrets are zeroized when
the load completes.

TOML-level limits (enforced before deserialization):

- Configuration file at most 1 MiB; agent document at most 256 KiB.
- Maximum TOML nesting depth 32; at most 4096 entries per table or array.
- String values at most 256 KiB; TOML datetimes rejected; floats must be finite.

## Environment interpolation

`${env:NAME}` is single-pass interpolation. `${env:NAME:-fallback}` uses the
fallback when the variable is unset; the fallback may be empty and is split on
the first `:-`. `$$` emits a literal `$`. Interpolation is allowed only in these
paths:

- `providers.<id>.endpoint`
- `providers.<id>.base_url`
- `providers.<id>.setup.<field>`
- `providers.<id>.api_key`
- `providers.<id>.auth_override.values.<field>`
- `providers.<id>.auth.values.<field>`
- `headers.<name>`
- `providers.<id>.headers.<name>`
- `providers.<id>.models.<model>.headers.<name>`
- model and model-override `variants.<variant>.headers.<name>`

`NAME` must be `[A-Z_][A-Z0-9_]*` (uppercase letters, digits, underscore, starting
with a letter or underscore). A missing variable, a non-UTF-8 value, or an
interpolation used anywhere else is a load error. A missing variable without a
default remains an error. Header templates are validated at load time but kept
unresolved for request-time expansion and stable manifests. Interpolation is not
available in permission patterns or agent documents.
