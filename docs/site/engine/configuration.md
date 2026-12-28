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
directory are optional.

There is no workspace layer: a `<cwd>/.cookie-agent/config.toml` or
`<cwd>/.cookie-agent/agents/` directory is not a configuration source. The
workspace root still supplies [AGENTS.md context](../extend/agents.md#agentsmd-context)
and project [skills](../extend/skills.md), which are context, not
configuration.

An omitted table keeps the defaults. An authored table replaces the built-in
table as a whole, and omitted fields in it use their defaults: the snippet
above leaves `overload_retries` and `backoff_ceiling_ms` at their defaults.
Unknown fields fail. The exceptions say so on their pages:
[`[headers]`](models.md#headers) merges with the built-in headers by name,
a runtime's `[runtimes.<id>.shell_environment]` and
`[runtimes.<id>.processes]` merge per key with the top-level tables
([Processes and machines](machines.md)), and an authored
`[context_compaction]` resets
[`[context_compaction.cache_expiry]`](models.md#before-the-cache-expires)
unless it sets it too. Model and variant sparse inheritance happens within
one provider definition.

Agents are separate [Markdown documents](../extend/agents.md), your own in
`agents/` and the [official ones](../extend/agents.md#official-agents) the
daemon keeps in `official_agents/`; [skills](../extend/skills.md) have
their own discovery rules. The client loads [tui.toml](../tui/configuration.md)
independently.

## Accepted top-level keys

Every key is optional. Unknown keys, including removed top-level `pricing`,
fail. Every key except `default_model`, `small_model`, and `utility_model`,
which are values, is a **top-level** table: write `[messaging]`,
`[delegation]`, and so on; a nested spelling such as `[runtime.messaging]`
is an unknown top-level field and fails.

| Key | What it sets |
|---|---|
| `default_model` | [Default models](#default-models): the model, or fallback list, agents reach as `${default_model}` |
| `small_model` | [Default models](#default-models): the model, or fallback list, agents reach as `${small_model}`, for subagents that carry out work |
| `utility_model` | [Default models](#default-models): the model, or fallback list, agents reach as `${utility_model}`, for the internal approval and title agents |
| **[Server and clients](server.md)** | |
| `server` | [Server](server.md#server): where the daemon listens, its tokens, and the daemon clients on this machine use |
| `update` | [Update checks](server.md#update): whether the daemon checks for new releases |
| `public` | [Public address](server.md#public): the public address share links and webhook URLs use, and a port that serves only those paths |
| `share` | [Share links](server.md#share): whether the daemon serves share links |
| `notifications` | [Push notifications](server.md#notifications): when the daemon pushes to phones and browsers, and what a notification shows |
| `speech` | [Voice input](server.md#speech): the transcription backends the web client's microphone uses, a language and spelling hint, and the recording limits |
| **[Sessions and recovery](sessions.md)** | |
| `sessions` | [Sessions](sessions.md#sessions): when finished sessions and subagents are archived on their own |
| `restart_recovery` | [Restart recovery](sessions.md#restart_recovery): whether sessions a daemon restart cut off resume on their own, and how far back the startup scan looks for them |
| `session_title` | [Session title](sessions.md#session_title): automatic titles and their length |
| `usage` | [Usage snapshots](sessions.md#usage): how often the persistent daemon saves usage aggregates |
| **[Models and context](models.md)** | |
| `model_retry` | [Model retry](models.md#model_retry): retries on one model before its fallbacks |
| `model_diagnostics` | [Model diagnostics](models.md#model_diagnostics): opt-in capture of failed model request bodies |
| `headers` | [Request headers](models.md#headers): headers sent with every model request |
| `context_compaction` | [Context compaction](models.md#context_compaction): when a session's history is compacted, and compaction before the prompt cache expires |
| `tool_output` | [Tool output](models.md#tool_output): how much of a tool's output the model sees inline |
| `subagent_output` | [Subagent output](models.md#subagent_output): how much of a subagent's report its parent sees inline |
| `deferred_tools` | [Deferred tools](models.md#deferred_tools): built-in tool groups sent up front instead of deferred |
| `agent_md` | [AGENTS.md context](models.md#agent_md): whether runs load `AGENTS.md` files |
| `loop_warning` | [Loop warning](models.md#loop_warning): whether the model is warned when it repeats the same tool calls |
| **[Approval](approval.md)** | |
| `approval` | [Approval](approval.md): the permission mode new sessions start in, how long an approval waits, and the reviewer's cache and context |
| **[Agents and memory](agents.md)** | |
| `delegation` | [Delegation](agents.md#delegation): delegation depth, concurrency, and how many subagents stay in memory |
| `messaging` | [Agent messaging](agents.md#messaging): limits on mail between agents |
| `producers` | [External producers](agents.md#producers): the largest message a plugin or runtime may send into a session |
| `memory` | [Memory](agents.md#memory): whether runs have memory, and the size limits of memory and its snapshot |
| **[Automation](automation.md)** | |
| `cron` | [Cron jobs](automation.md#cron): whether jobs fire, failures, history, and missed fires |
| `webhooks` | [Webhooks](automation.md#webhooks): whether webhooks are accepted, body sizes, rate, failure, backlog, and history limits |
| **[Processes and machines](machines.md)** | |
| `shell_environment` | [Shell environment](machines.md#shell_environment): the environment runtimes start processes in |
| `processes` | [Processes](machines.md#processes): each agent job in a systemd scope of its own, and a memory limit for them all |
| `acp` | [ACP agents](machines.md#acp): agents every runtime offers, idle shutdown, and steering |
| `transfer` | [Transfers](machines.md#transfer): the most one `transfer` call moves |
| **Elsewhere** | |
| `skills` | [Official skills](../extend/skills.md#official-skills): `official`, whether the daemon keeps the official skills up to date and offers them |
| `agents` | [Official agents](../extend/agents.md#official-agents): `official`, whether the daemon keeps the official agents up to date and offers them, and `default`, the agent new sessions start with |
| `providers` | [Providers](../extend/providers.md) |
| `mcp` | [MCP](../extend/mcp.md): `servers`, and `idle_stop_after` (how long a server no session wants stays connected) |
| `plugins` | [Plugins](../extend/plugins.md) |
| `runtimes` | [Runtimes](../runtimes/templates.md) |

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
and the next ones take over when it fails. An edit reaches open sessions at
their next run: a session keeps its model, runs it first, and falls back
along the edited list; a model that is gone gives way to the list, and the
run says so.

The [official agents](../extend/agents.md#official-agents) use them in tiers:

| Field | Official agents on it |
|---|---|
| `default_model` | the root agent, `primary` |
| `small_model` | the subagents `worker` and `explore`; to fall back to `default_model`, list `"${default_model}"` after its model |
| `utility_model` | the internal `approval` and `title` agents, then the session's own model; an ACP session's approval reviewer |

The variant chosen for `utility_model` is the approval reviewer's effort;
a low variant keeps reviews cheap, since reasoning output dominates what
each review costs ([the reviewer's cache](approval.md#the-reviewers-cache)).

Only the keys' grammar and the fields' references are checked when the
file loads. Whether a model is
available is a runtime matter: a model whose provider is disconnected loads
fine, and the agent entries naming it are skipped until it is available
again. See [agents](../extend/agents.md#models) for how documents use them
and [onboarding](../quickstart.md) for setting them from a client.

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
| `public.listen` | At once: the old port closes and the new one opens; a port that cannot be opened is named in the diagnostics until it opens (see [Public address](server.md#public)) |
| `server.page_url` | At once for links and clients; plugins learn it when the daemon restarts |
| `server.session_idle_eviction_after` | At once, from the next check of idle sessions |
| `runtimes.<id>.mcp`, `runtimes.<id>.acp` | At once, for a connected runtime: added servers and agents start, removed ones stop, changed ones restart (see [Runtime templates](../runtimes/templates.md)) |
| `processes`, `runtimes.<id>.processes` | At once, for the processes each connected runtime starts afterwards; the slice's memory limit is set again (see [Processes](machines.md#processes)) |
| `shell_environment`, `runtimes.<id>.shell_environment` | At once: each connected runtime captures again, and processes it starts afterwards get the new environment; a reload captures again even when nothing changed (see [Shell Environment](machines.md#shell_environment)) |
| `server` (its other keys), `update.check`, `plugins`, a template's `command`, `env`, and timeouts | Only after the daemon restarts; the reload reports them as needing a restart, and a client can restart the daemon (see [Restarting the daemon](../daemon/persistent.md#restarting-the-daemon)) |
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
# After defining the custom.example provider:
cookie config set 'providers."custom.example".endpoint' https://llm.example/v1
cookie config unset model_retry
cookie config remove agents/reviewer.md
cookie config reload                    # after editing the files by hand
cookie config status
```

`set` takes a dotted key with TOML quoting and a TOML value; a value that is
not TOML, such as a bare URL, is a string. It edits only that key, keeping the
rest of the file and its comments. `edit` asks to edit again when the daemon
refuses the result. See the [custom provider example](../extend/providers.md#custom-model-example)
for the other required fields.

## State kept beside the configuration

Some files in the data folder are what the daemon learned, not
configuration: they are not validated as authored files, and an unreadable
one counts as empty and is written again. Delete one, or an entry in it, to
make the daemon try again:

- `native-compaction.json`, the providers the daemon stopped attempting
  [native compaction](../sessions/compaction.md#the-provider-record) for;
- `deferred-tools.json`, the models that refused
  [deferred tools](../reference/tools.md#deferred-tools).

Each entry expires after 7 days, and is dropped when the provider's
configuration changes. `cookie config status`, the TUI's `/config`, and the
web client's settings list both records' entries as notes.

## Strictness and limits

Every authored file is parsed strictly. Unknown keys, leftover `schema` or
`schema_version` keys, wrong types, and malformed content are hard errors with an
actionable path, key, and line where available.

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
