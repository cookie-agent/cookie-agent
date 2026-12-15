# Agent

Agents are Markdown documents with YAML frontmatter. The filename is the agent
ID. An agent defines the system prompt, permission-controlled tool access, its
model fallback chain, and its runtime limits. The daemon keeps the
[official agents](#official-agents) up to date in
`~/.cookie-agent/official_agents/`, and supplies no agent of its own beyond
a fallback for compaction.

Author agents under `~/.cookie-agent/agents/`. That user directory and the
official agents' folder are the only places agent documents are read from: a `<cwd>/.cookie-agent/agents/` directory
is never opened for agent documents or presets, and leftover files there are
ignored without a warning. (`AGENTS.md` files there are still read as
[context](#agentsmd-context).)

## Agent document structure

Each file has strict YAML frontmatter and a nonempty Markdown body:

The filename is the agent ID: lowercase letters and digits separated by single
hyphens, starting with a letter or digit, at most 64 bytes. Files are limited to
256 KiB; frontmatter and body are each limited to 128 KiB. Nested maps and lists
have at most 256 entries and depth 16. YAML anchors, aliases, tags, merge keys,
and `${env:` interpolation are rejected. The examples below are complete agent
documents; replace their model IDs with models available in your runtime.

Agent documents do not declare a schema or version. A leftover `schema` field is
a hard error directing the author to remove it; every other unknown field,
wrong type, or malformed YAML construct is also rejected.

```markdown
---
description: Reviews changes for correctness
mode: subagent
enabled: true
models:
  - { model: "openai/gpt-5", variant: null }
limits:
  max_output_tokens: 2048
permissions:
  read: allow
  write: deny
  bash:
    "git diff*": allow
    "*": ask
  subagent: deny
---
Review the requested change and report concrete findings.
```

### Frontmatter keys

| Key | Type | Default | Description |
|---|---|---|---|
| `description` | string | *(required)* | 1–512 bytes, no control characters. Shown in the TUI and snapshots. |
| `mode` | string | *(required)* | `primary`, `subagent`, `all`, or `internal`. |
| `enabled` | boolean | `true` | Disabled agents are never runnable as roots, delegation targets, or internal backends. |
| `models` | array | `[]` | Ordered model chain; must be nonempty for `primary` (unless the document has an `acp` block). Other modes may omit it. In an ACP agent's document, the agent's own model and effort values; see [ACP agent documents](#acp-agent-documents). |
| `limits` | table | defaults below | Timeouts and token bounds. |
| `permissions` | table | `{}` | Ordered action permission map; see [Permissions](#permissions). At most 256 rules. |
| `agent_md` | boolean | *(unset)* | Load [AGENTS.md context](#agentsmd-context) for this agent's root runs. Unset follows `[agent_md] enabled`; a value overrides it. Rejected on `subagent` and `internal` agents, which never load AGENTS.md. |
| `acp` | table | *(unset)* | Makes the document an ACP agent's; see [ACP agent documents](#acp-agent-documents). |
| `tool_groups` | table | `{}` | Which tool groups the agent is offered: selectors such as `coding`, `coding@labpc`, `mcp:exa`, `"mcp:*"`, or `plugin:browser`, each `on`, `deferred`, or `off`; see [Tool groups and skills](#tool-groups-and-skills). Rejected on `internal` agents. |
| `skills` | table | `{}` | Which skills the agent loads: skill names or patterns, each `on` or `off`; see [Tool groups and skills](#tool-groups-and-skills). Rejected on `internal` agents. |

`max_output_tokens` applies in every mode and defaults to `0` in all of them. A
nonzero value caps each request at the smaller of the document value and the
model's own output limit. For the non-internal `primary`, `subagent`, and `all`
modes, `0` means no document cap: the request sends the model's
`generation_options.max_output_tokens` when one is configured, otherwise the
model's full output limit.

Internal agents run on `${parent_model}` by default, so `0` there means they
inherit the owner run's output cap the same way they inherit its model. The
effective cap for an internal request is the smaller of the model's own output
limit and the first nonzero value of the internal document's
`max_output_tokens` and the owner run's `max_output_tokens`; when both are `0`
the model's default applies as above, and a request is left uncapped only when
the model has neither a default nor a known output limit. An explicit nonzero value in the internal document therefore still
wins over inheritance, subject to that model minimum. All three built-in
internal documents declare `0` and inherit.
`timeout_ms` applies only to internal agents. For other modes, a nonzero value is
a hard error. Internal agents use the configured timeout exactly; zero or an
omitted value uses the 30-second default. The built-in `compaction` agent has a
3-minute default, and an authored `compaction.md` can set its own exact timeout.
The timeout bounds each model of the agent's chain, its retries included: a
transient failure (a dropped connection, an overload, a retryable 429 or 5xx)
is retried on the same model with the budgets and backoff of
[`[model_retry]`](../engine/models.md#model_retry) while the wait ends before that
model's timeout, and only then does the agent move to its next model. Other
failures move on at once.

Tool visibility is derived only from `permissions`. Whatever no rule
matches asks, so with no `permissions` field every tool is offered and each
call asks. An action's tools are hidden only when the run's merged rules (the
defaults, the agent document, and the session overlay; see
[Session permission overlays](#session-permission-overlays)) hold a `"*"`
deny for it and no `allow` or `ask` rule — any resource pattern counts, even
if a competing deny wins at execution time. `edit`
uses the `write` action. Delegation tools additionally require a `subagent` map
naming at least one eligible target. See
[Permissions](#tool-availability-and-delegation).

The former `tools` field is removed. Documents that still declare it fail
with an error naming `tools` and directing the author to `permissions`; remove
the field and express tool visibility and call policy in the permission map.

The former `model_fallback` field is also removed. Documents that still declare
it fail with an error directing the author to `models`.

The former `limits.max_input_tokens` field is removed. Internal-agent input
budgets now come from each resolved model's input limit, or its context limit
minus its effective output reserve (at most 32,000 tokens or half the context); candidates that cannot fit an invocation are skipped. A model
whose context limit is unknown uses a 16,384-token input budget.

The durable protocol event for advancing through a model chain remains named
`model_fallback` for wire-schema compatibility. This event name is independent
of the agent-frontmatter `models` key.

### Models

`models` is the ordered model chain. Each entry is a mapping with `model`,
optional `variant`, and optional `cache`, or a plain string, which is the
entry's `model` with nothing overridden; the two forms mix freely:

```yaml
models:
  - ${default_model}                               # model and variant from config.toml
  - { model: "${small_model}", variant: "max" }    # the variant overridden
  - ${utility_model}                               # the cheap model of approvals and titles
  - deepseek/deepseek-flash                        # a plain model key
```

YAML reads `- ${default_model}` as a string without quotes; only an entry
starting with `{` or `[` needs them. Any other entry shape, such as a number
or a mapping with unknown keys, is an error.

`model` is a model key or one of four variables, which carry a model and its
variant together, or a field's whole fallback list:

| Variable | Names | Allowed in |
|---|---|---|
| `${default_model}` | [`default_model`](../engine/configuration.md#default-models) in `config.toml` | any agent |
| `${small_model}` | [`small_model`](../engine/configuration.md#default-models) in `config.toml`: subagents that carry out work | any agent |
| `${utility_model}` | [`utility_model`](../engine/configuration.md#default-models) in `config.toml`: approvals and titles | any agent |
| `${parent_model}` | the model the owner run is using | internal agents only |

The `variant` field is optional. For a model key, omitted selects the model's
configured default variant, the string `"base"` selects the base variant
explicitly, and any other string selects that named variant. Beside a
variable, a `variant` applies to each of the field's models that has no
variant of its own and has a variant of that name; the others keep the
variant the field gives them, and a model given none runs on its default
variant ([default models](../engine/configuration.md#default-models)).

A field holding a fallback list puts all of its models at the variable's
place in the chain, and a model already earlier in the chain is not added
again.

The variables resolve when the agents compile: at start and on every
configuration reload, so changing `default_model` retargets every agent that
uses it without touching documents. The new chain applies to new sessions and
to a model picked explicitly; a session that already exists keeps the model
and fallback chain it was running on, unless that model is gone, when it
moves to the agent's current default. An entry naming a field that is not set
is skipped, and the agent reports the field: `unset_models` in the agent
listing, and a configuration diagnostic ("agent `explore` skips a `models`
entry: `small_model` is not set") in `cookie config status` and `/config`.
Later entries still apply. An agent left with no entry is unavailable until
the field is set.

A primary agent must declare at least one entry. The chain may contain up to
256 entries with no duplicates, compared as written: `${default_model}` and
the key it currently names may both appear.

`cache` uses the provider-specific shapes documented under
[`[providers.<id>.cache]`](providers.md#prompt-caching). The
resolution order is family default, provider `cache`, then entry-level `cache`
for that binding. This is resolved independently for every fallback, including
mixed-provider chains. OpenAI-compatible cache keys are provider-only.

The entry-level table contains one `anthropic`, `bedrock`, or `openai` shape
matching the binding. It replaces the provider policy rather than merging it;
its unset Anthropic or Bedrock fields take the family defaults of the run's
session layer, root or subagent ([prompt caching](providers.md#prompt-caching)).
A subagent with no `models` of its own runs its parent's models with the
parent's entry-level `cache`.
`cache: {}` explicitly selects no structural strategy; first-party OpenAI and
Azure still send the unconditional session-ID cache key.

### Modes

- `primary` — runnable as a root session agent. Must declare at least one model
  fallback.
- `subagent` — runnable only as a delegation target. Must be enabled to appear in
  another agent's `subagent` map.
- `all` — runnable both as a root and as a delegation target.
- `internal` — engine-only (see below). Cannot be selected as a root or a
  delegation target.

See [System Prompt Composition](../reference/system-prompt.md) for the exact
prompt, skill-listing, plugin, cache, and history assembly order.

### ACP agent documents

An ACP agent runtimes offer (see [ACP agents](../runtimes/tools.md#acp-agents))
is listed under the key of its declarations, `claude` for
`[runtimes.local.acp.agents.claude]`, and takes its cookie settings from the
document of that name, which every runtime that offers it shares; other
documents can run the same declaration under their own IDs with
`acp.agent`. Its `acp`
block, even `acp: {}`, marks the document as the agent's: it is an agent
only while a runtime declares it, and a document of that name without the
block is a daemon agent, whose ID wins over the declarations (the
configuration status says so).

```yaml
# ~/.cookie-agent/agents/codex.md
---
description: Codex on labpc, for refactors
mode: all
models: [{ model: "gpt-5", variant: "high" }, "gpt-5-mini"]
acp:
  mode: auto
tool_groups:
  coding: off
permissions:
  read: allow
  bash: { "git *": allow, "*": ask }
---
You review changes for this project before they are committed.
```

| Key | Type | Default | Description |
|---|---|---|---|
| `models` | array | `[]` | The model and effort the agent's sessions start with, a fallback chain over the agent's own values; see below. |
| `acp.agent` | agent ID | the document's ID | The declaration the document runs, the key of a `[runtimes.<id>.acp.agents.<agent>]` table; several documents may run one. See [Several documents over one agent](acp-agents.md#several-documents-over-one-agent). |
| `acp.mode` | string | the agent's `auto`, else its default | The mode the agent starts its sessions in, by mode ID. |
| `acp.config` | table of strings | `{}` | Initial values of the agent's config options, by option ID (`"true"` or `"false"`, quoted, for an on/off option such as Claude Code's `fast`); an unknown option or value is reported in the session and skipped. |

Which of cookie's tools the agent gets through the MCP bridge is the
document's [`tool_groups`](#tool-groups-and-skills): an ACP agent's defaults
turn `web` off, since a fetch reads the same page from nearly any machine
and the harness has its own, and `web: on` brings it back. Cookie's `read`,
`write`, `edit`, and `bash` (the `coding` group) are offered by default, for
every attached machine, the agent's own included (see
[Several machines](acp-agents.md#several-machines)). The former
`acp.hide_tools` is removed: a document that declares it fails, naming
`tool_groups`.

- `models` names values of the agent's own options, not cookie's model
  keys. Each entry's `model` is a value of the agent's model option (the
  option of category `model`, else the option `model`), such as Claude
  Code's `opus`, and its `variant` a value of its effort option (category
  `thought_level`), such as `high`, or `null` (or no `variant`) for the
  agent's default effort; a plain string is an entry with no variant. The
  model and variant pickers show each value's ID dimmed beside its name,
  as they show a native model's `provider/model` key and a variant's ID.
  When the agent's session
  starts, the first entry whose model the agent offers applies, then its
  variant; when the agent offers none of them, or not the variant, the
  session says so and the agent keeps its own. Entries are 1–256 bytes
  without control characters, each model once, at most 256 entries, and
  take no `cache`.
- `models` decide the model and effort options: `acp.config` values for
  either are ignored, and the configuration status (`cookie config
  status`, the TUI's `/config`, the web's configuration page) says
  `models` takes precedence. A draft's or session's own choices still
  apply after `models`, and a draft shows what `models` picks.
- `${default_model}`, `${small_model}`, `${utility_model}`, and
  `${parent_model}` name cookie's
  models, which an ACP agent does not run on: such an entry is skipped
  with a configuration diagnostic (``agent `claude` skips a `models` entry:
  `${default_model}` names one of cookie's models, ...``), and the document
  still loads.
- The document names no `agent_md` (the agent reads its own context
  files), nor `limits`, nor mode `internal`. Its body may be empty; a nonempty body is sent with the
  session's first prompt to the agent, ahead of the attachments, the tool
  instructions, and the memory snapshot ([What the first prompt carries](acp-agents.md#what-the-first-prompt-carries)).
- `permissions` decide the calls the agent makes of cookie's tools, as for a
  model, and the agent's own permission requests, whose ACP tool kind maps
  to an action:

  | ACP request | Decided as |
  |---|---|
  | `read`, `search` | `read`, by the location's path |
  | `edit`, `delete`, `move` | `write`, by the location's path |
  | `execute` | `bash`, by the command |
  | `fetch` | `web_fetch`, by the URL |
  | a tool of an MCP server the agent connects itself (`mcp__<server>__<tool>`) | `mcp`, by `<server>_<tool>`, the name cookie gives the same tool |
  | a tool of cookie's own MCP server (`mcp__cookie__<tool>`) | allowed at once: the call reaches cookie, whose rules decide it |
  | `think` | allowed |
  | `switch_mode`, any other kind | asks, through the approval flow |

  A file request (`read` through `move`) that names no path, in its
  locations or its raw input, asks too: its title is never read as a path.

  A request with several locations needs each allowed, so
  `bash: {"git *": allow}` allows the agent's own `git` as it allows
  cookie's `bash` tool, and `mcp: {"exa_*": allow}` covers both cookie's
  and the agent's `exa` tools. Cookie answers with the agent's allow-once
  or reject-once option, never an "always" one.

## AGENTS.md context

Native root sessions load instructions when the context is first composed,
at a [refresh point](../specs/frozen-context.md#6-a-frozen-context-for-every-model), and at
compaction. Ordinary follow-up runs replay the frozen text rather than
re-reading it. The agent's `agent_md` frontmatter overrides the daemon's
[`[agent_md].enabled`](../engine/models.md#agent_md) switch.

The files are read general to specific:

1. **Daemon user.** The daemon reads `agents/AGENTS.md` in its configured user
   directory (normally `~/.cookie-agent/`). If the selected preset has
   `agents/<preset>/AGENTS.md` there, it replaces the shared file. This layer
   is read once, even without a project or a coding runtime. Both names are
   reserved for plain text, not agent documents with frontmatter.
2. **Daemon project.** A session in a [project](../concepts/projects.md) adds
   the project's `projects/<id>/AGENTS.md` from the daemon's user directory.
3. **Workspace.** Each coding attachment supplies only its workspace-root
   `AGENTS.md`. A new attachment can add its root in place without re-reading
   the other layers.
4. **Directories on demand.** A prepared native `read` of a file, `edit`, or
   `write` checks only the target's ancestor directories below the workspace
   root, outermost first. Directory listings do not start discovery. After
   authorizing the tool call, Cookie reads only candidate `AGENTS.md` files
   allowed by ordinary read permissions (`ask` and `deny` are skipped). A
   first-touch edit or write with new instructions is held even when a read
   in the same parallel batch found them. The model receives a scoped reminder
   after the results and may retry. An authorized lookup that fails also holds
   the mutation. Older runtimes provide root instructions only.

The old workspace `.cookie-agent/agents/` instructions are not a fallback.
Move shared or preset text you still want into the daemon user directory
and repository-specific instructions into the workspace root. Cookie does
not copy, delete, or migrate these files. ACP harness discovery and Cookie's
ACP bridge behavior are unchanged. Delegated and internal runs do not start
native root discovery; inherited and forked history still works as before.

Missing files add no model text. Files larger than 2 MiB are skipped in full;
unreadable or non-UTF-8 files produce diagnostics without their contents.
Files are recorded with their sources and replayed as a user context turn,
not added to the system prompt. Repository-controlled instructions enter model
context automatically; see the [security guidance](../daemon/security.md#agentsmd-context-files).

## Subagent tools

`delegate_subagent` requires a short `description`, a self-contained `prompt`,
an allowed `agent_type`, and accepts optional `background` and
`inherit_context` arguments. `delegate_subagent` is a
[background-capable](../reference/tools.md#background-calls) tool that runs in the
foreground by default: a foreground call blocks and returns the child's first
turn as a concise result teaser. A background call, or a foreground call the
user moves to the background, returns immediately with the child's handle;
admission still waits for any required permission approval. A child is
addressed everywhere by its short tree-unique handle
(`<agent_type>_<8 hex>`, e.g. `explore_1a2b3c4d`) or a full session UUID; a
partial, foreign-tree, or fabricated reference is rejected with a
self-repairing error listing the live candidates. For a
new child, the description becomes the delegated session title. It is truncated
to `session_title.max_chars` using the same Unicode-character limit as generated
titles; invalid title text rejects the delegation.

Follow-up work for an existing child goes through `send_message`, not a
second `delegate_subagent`: a message joins the child's current turn, or
starts a turn when it is idle, with the delegation link, results, reports,
and stop behaving as for its first task.

`inherit_context = true` seeds a newly created child's initial model history
from the parent's assembled history at delegation time. Only user and assistant
text is copied: system content, files, tool calls, and tool outputs/results are
dropped. The retained text is capped at 64 KiB by truncating the oldest content
first. This is a capability and privacy boundary: retained parent text crosses
into the child agent's model context and must be appropriate for that child.

A new child is attached to the same [runtimes](../specs/runtimes.md) as the
root session of its tree, under the same attachment names, and records those
attachments in its own log. A child messaged later keeps its own attachments. The child composes its
tools from its own attachments the same way the parent does.

Background sessions move through `queued`, `running`, and a terminal
`completed`, `failed`, `interrupted`, or `cancelled` state.

A subagent reports **every turn it finishes** to its direct parent, whatever
started the turn: the delegation, `send_message` mail, or its own
background results. The report is a `<subagent_report session_id="…"
status="…">` message steered into the parent, carrying a preview of the turn's
final assistant message (see
[`[subagent_output]`](../engine/models.md#subagent_output)), the status, and the total
line count; it wakes an idle parent. The one exception is the first turn of a
foreground call, whose report is the tool result instead. Each turn reports
exactly once, across retries and restarts; a grandchild reports to its own
parent only. A turn that ends on a [silent reply](../specs/silent-replies.md)
(`<no_reply/>`) reports nothing, and does not wake the parent; a parent
waiting on the call itself, or reading `read_subagent_result`, still gets
its text.

Use `read_subagent_result` with the child's handle or UUID (or those of any
other session of the tree) and a 1-based
`offset` and a `limit` to read the last assistant message of the child's most
recent turn in pages, numbered from 1 as `read` numbers a file's lines, with
its 4 KiB line cut and continuation marker; a running child (including one just woken by `send_message`)
reports as running and returns no text. It never waits. If a background child
is still running, tell the user that you are waiting and end the turn; its
report will wake this parent session.

A child's running turn appears among the parent's background calls under its
handle. `stop_background` with the handle cancels that turn, whichever turn it
is, and returns once it has ended; its report follows with
`status="cancelled"`. A queued delegation is dropped instead. Stopping an idle
child is an error. The child can still be messaged afterwards.
Cancelling or interrupting the parent's run does **not** stop its children: a
foreground `delegate_subagent` call it was waiting on ends cancelled, with a
result that says who interrupted the run and that the subagent keeps running
(`The user interrupted this run. ...` for the user), and the child
keeps running and reports its turn as if the call had been moved to the
background; the report still wakes the parent. Result and stop operations reject sessions that are not direct
children of the caller.

The former `steer_subagent` tool is removed. Agents reach children and other
same-tree peers with `send_message`, and sessions of other trees by full UUID.
It is governed by the dedicated `message` permission action (by default a
delegated run messages its tree, a root run follows its `subagent` rules, and
mail to another tree follows `subagent` for a root run and asks for a
delegated one) and can also wake finished sessions. See the [tool reference](../reference/tools.md#agent-messaging) and
the [messaging migration notes](../specs/agent-messaging.md#migration-notes).

Terminal delegated sessions are paged out of memory when their session tree's
resident child count exceeds `delegation.max_resident_subagents` and their last
run has been idle for longer than `delegation.idle_eviction_after`. Each tree
is capped on its own, so one tree's activity never pages out another tree's
children. This is a soft trigger: running,
queued, recently active, pending-input, pending-approval, and not-yet-notified
children remain resident even above the configured count. Eligible children
are selected oldest-idle first. A root session's whole tree pages out once
nobody has used or watched it for `server.session_idle_eviction_after`
(30 minutes unless set). Waiting on a producer alone
(a background call, a subagent, an external producer, or a goal) keeps no
session in memory: when the producer sends, the session reloads and the send
is accepted as if it had stayed. A scheduled wake or a message not yet
delivered still keeps it.

Paging happens only after event appends have been synced and, for background
work, after the parent completion teaser is durable. Session listings retain
lightweight metadata for paged children. Opening one in the TUI, reading its
result, or sending it a message transparently
reopens its event log and rebuilds the in-memory projection and actor.

On attach, the TUI replays the selected session and the tree's live children
(running or idle). A finished child's history loads when you open it in the
Agents panel, so resuming a tree with many long finished children stays fast.
A finished child that is woken again is picked up on the next tree refresh.

## Official agents

The daemon keeps cookie's own agents up to date, as it does the
[official skills](skills.md#official-skills): it fetches them from
`https://cookie-agent.github.io/agents/` (the `cookie-agent/agents`
repository) at start and every 24 hours, checks each document against the
index's SHA-256 and against this build's parser, and keeps them in
`~/.cookie-agent/official_agents/`, which only the daemon writes. A refresh
that changes them reloads the configuration, so new runs see the change at
once; a run in progress keeps the agent it started with.

| Agent | Mode | `models` | What it does |
|---|---|---|---|
| `primary` | `primary` | `${default_model}` | The user's assistant across their devices, and the default agent: answers and does the work, attaches machines as it needs, and delegates to `explore` and `worker` |
| `explore` | `subagent` | `${small_model}` | Reads and searches, never writes, and reports what it found |
| `worker` | `subagent` | `${small_model}` | Carries out one delegated task, implementation included |
| `approval` | `internal` | `${utility_model}`, then `${parent_model}` | The [approval reviewer](#the-approval-reviewer) |
| `title` | `internal` | `${utility_model}`, then `${parent_model}` | Session titles |
| `compaction` | `internal` | `${parent_model}` | Checkpoint summaries |

They come with one [template](#templates), `_acp`, which ACP agents without
a document of their own follow.

Their `permissions` name every action explicitly, defaults included, each
line with a comment saying whether it is a default and what it does, so a
document shows its whole policy. `bash` asks, except a list of read-only
commands (`ls *`, `cat *`, `rg *`, `git status*`, `git diff*`, …); such a
pattern also matches a longer command that starts the same way, so narrow it
if that matters to you. `explore` also calls the tools of the read-only MCP
servers onboarding offers (`exa_*`, `context7_*`, `deepwiki_*`) without
asking; other MCP tools ask.

- **Your own document wins.** A document in `agents/` with an official
  agent's ID replaces it whole, frontmatter and body; no refresh touches
  it. Copy an official agent there to change it, or to keep its permissions
  as they are: refreshes apply as they arrive, permissions included.
- **A document this build cannot use** is left out with a configuration
  diagnostic, and the copy kept before it stays; it never fails the load.
- **`[agents] official = false`** stops the refreshes and leaves the
  official agents unused.
- **Presets.** The same source carries the ACP agents and MCP servers
  [onboarding](../quickstart.md) offers (`acp_presets`, `mcp_presets` in its
  `index.json`), kept in `official_agents/.presets.json`. Onboarding writes
  a preset's values into `config.toml`; a later change to the preset does
  not rewrite them.
- **The agents panel** (`/agents` in the TUI, the Agents view on the web,
  `cookie agents customize|disable|enable|reset|replace`) does this for
  you: Customize writes a document that inherits the official one, with
  the inherited keys as comments, and opens it; Turn off writes `enabled:
  false`; Reset deletes your document; Replace copies the official one
  whole. See [the agents panel](../clients/tui.md#the-agents-panel).
- **`cookie agents list`** shows each agent with where it comes from
  (`user`, `official <version>`), `cookie agents update` refreshes now, and
  `cookie agents check <dir>` checks documents before they are published.

### The default agent

```toml
[agents]
default = "primary"
```

`default` names the agent a new root session starts with when neither its
client nor its [project](../concepts/projects.md) chooses one, and the agent
a later turn falls back to when its own agent is gone. Unset, it is
`primary`. A default that names no agent able to start a session (none of
that ID, disabled, or not `primary` or `all`) is a configuration diagnostic,
not a load error, since the official agents arrive after the configuration
loads; new sessions then start on the first agent that can run as a root,
and creating one fails when there is none. Clients read the default from
the agent listing.

There is no starter kit: onboarding sets the models, and fetches the
official agents when the default agent is missing.

## Layering and replacement

User agent documents and the official ones form one registry by agent ID;
a user document replaces the official one of its ID whole. The IDs
`approval`, `compaction`, and `title` are reserved for internal agents: a
document with one of those IDs must use `mode: internal`. Nothing is
synthesized when no agent can run as a root: a session needs one, and the
official `primary` is it unless you wrote your own.

An agent document that names no key for an action gets that action's
defaults (see [Listing runtimes](#listing-runtimes),
[MCP default](#mcp-default), and the
[defaults table](../concepts/permissions.md)): every agent that is not
internal reads every file, edits files in its workspace and asks for any other
path, fetches the web, is offered MCP tools and asks before
each call, and delegates to no subagent unless its document names one. Memory has a default too, by whether
the run is delegated rather than by mode (see
[Memory permissions](#memory-permissions)). `cron` defaults the same way:
a root run may manage cron jobs and a delegated one may not (see
[Cron permissions](#cron-permissions)), and so does `asset`: a root run may
read, show, write, and delete assets, and a delegated one is denied them
(see [Assets and figures](../sessions/assets.md#permissions)).

## Agent presets

Agent presets provide named, complete agent sets without duplicating every
shared document. Markdown files directly under `agents/` are shared and are
available when no preset is selected. A directory exactly one level below
`agents/` defines a preset:

```text
~/.cookie-agent/agents/
├── primary.md
├── reviewer.md
├── python/
│   ├── primary.md
│   └── test-writer.md
└── rust/
    ├── primary.md
    └── unsafe-reviewer.md
```

Selecting `python` produces an effective set containing every shared agent,
then fully replaces shared documents whose IDs also exist in `agents/python/`,
and finally adds preset-only IDs such as `test-writer`. Selecting `rust` applies
the same rule independently. Replacement is whole-document replacement: fields,
permissions, model chains, and prompt bodies never merge between same-ID files.

Preset names use the same lowercase alphanumeric and hyphen grammar as agent
IDs, with at most 64 bytes. Presets may add new IDs. The `default` ID remains
non-authorable, and authored `approval`, `compaction`, and `title` documents must
remain internal. Every shared and effective preset set is validated separately,
including delegation targets. Internal built-ins and the synthesized `default`
agent are resolved independently for each effective set.

Only one directory level is supported. Nested directories, non-Markdown entries,
invalid names, malformed documents in unselected presets, and files over 256
KiB are hard configuration errors.

No preset is selected by default. In the TUI, run `/preset` and choose either
`default (shared agents)`, which selects none, or a discovered preset. The choice updates the active root
session's draft for its next run and is also used by `/new` when creating future
root sessions. If the current draft agent is not root-runnable in the new
effective set, the TUI selects that preset's `primary` or first runnable agent.
The choice is in memory only: it is not written to configuration and resets to
`default` when the TUI restarts.

For headless runs, pass the preset explicitly:

```bash
cookie run --preset python --agent primary "Implement the data pipeline"
cookie run --preset rust --agent unsafe-reviewer "Review the FFI boundary"
```

The selected preset is stored in the session's creation selection and is the
default when the session is resumed. Root sessions may select another preset for
any later run; `cookie run --resume-session <id> --preset rust ...` applies
`rust` to that run without rewriting the creation selection. Each run records
its exact preset, agent snapshot, and model bindings in its events, so history
always shows what ran.

A later turn resolves against the live configuration. When the selection it
continues from names a preset, agent, model, or variant that no longer exists,
the turn falls back instead of failing: an unknown preset to the shared agents,
a missing agent to `primary` (or the first root-runnable agent), and a missing
model to the agent's first available model. An explicitly requested agent or
model that does not exist is still an error.

Delegated sessions inherit the preset of the parent run that created them,
including when the parent switched presets after session creation, and later
runs stay on that preset. Each later run looks the delegated agent up by ID in
the live configuration, falling back to the default agent when it is gone.

## Internal agents

The harness runs three internal agents, from the [official agents](#official-agents)
unless you wrote your own. They emit their own event family
(`internal_agent_started`, `internal_agent_finished`, ...). Compaction and
title are stateless, text-only calls. The approval reviewer keeps one
conversation per session and can use a single [read-grant tool](#the-approval-reviewer).

| ID | Role | Default model | Default limits |
|---|---|---|---|
| `approval` | The approval reviewer of the `auto_approve` modes, with one cached conversation per session ([The approval reviewer](#the-approval-reviewer)) | `${utility_model}`, then `${parent_model}` | 60 s timeout; window of the model's context; max output tokens inherit the parent run's cap |
| `compaction` | Summarizes context into a checkpoint | `${parent_model}` | 3 min timeout; model-derived input budget; max output tokens inherit the parent run's cap |
| `title` | Generates a concise session title from the opening user messages (the first `session_title.max_input_messages`, default 4) | `${utility_model}`, then `${parent_model}` | 30 s timeout; model-derived input budget; max output tokens inherit the parent run's cap |

`approval` and `title` run on `utility_model` when it is set and available,
else on the parent run's model. `compaction` stays on `${parent_model}`, which
keeps the session's prompt cache warm. `${parent_model}` is the model the
parent run is currently using — including its position in the fallback chain:
if the run has fallen back to its second model, internal agents resolve to
that second model too. An ACP agent's session has no model of its own, so its
approval reviewer runs on `utility_model` alone; without it the review fails
and `ask` requests go to the user. An internal agent's input budget is derived from each
resolved model's input limit when it declares one, otherwise from its context
limit after reserving its effective maximum output (at most 32,000 tokens or half
the context), with a minimum of one token. A model with an unknown context limit uses a
16,384-token input budget. Agent documents cannot set an input-token cap.

The title agent runs only for root sessions that still need an automatic title.
Delegated sessions already have the `delegate_subagent` description as their
title, so they never invoke the title agent.

The official documents are replaced by authored documents with the same ID,
`mode: internal`, and an explicit `models` list. `${parent_model}` is
allowed only in internal agents. When an internal agent document is
missing (official agents off or not fetched yet, and none authored), is
disabled, or its fallback chain yields no available model, the internal call
fails safely (approval escalates to the user with the reason
`internal_agent_failed`, compaction is skipped, and title falls back to an
input excerpt) and a failed `internal_agent_finished` event is recorded.
Compaction alone never goes missing: without an authored or official
`compaction.md`, the daemon runs the compaction prompt it carries on
`${parent_model}`, so a long session never fails at its context limit for
want of a summary.

Example replacement — run compaction on a cheaper model while the primary run
keeps its own selection:

```markdown
---
description: Context compaction on a fast model
mode: internal
enabled: true
models:
  - { model: "openai/gpt-5-mini", variant: null }
limits:
  timeout_ms: 30000
  max_output_tokens: 4096
permissions: {}
---
{{default_prompt}}
```

### The approval reviewer

The `approval` agent decides the `ask` calls of the `auto_approve`,
`auto_approve_n`, and `auto_approve_y` modes. Each session has one reviewer
conversation, kept in a log of its own beside the session's, which no
session list or tree shows: each turn is stored as it was sent, so a daemon
restart sends the same bytes and the provider's prompt cache keeps hitting,
and each review reads only what happened in the session since the previous
one. Each review adds one `user` turn and the reviewer's answer:

- **The first turn** opens with the project's instructions (the root
  session's `AGENTS.md`, at most 4,000 tokens) and everything so far;
- **each later turn** holds what happened since the previous review;
- **every turn** ends with the call to decide in `<approval_request>`: its
  name, where it runs, what the permission rules saw, and its arguments.

What the reviewer sees, in log order:

| Entry | Label | The user's authority |
|---|---|---|
| A message from a person in a client | `[user]` | yes |
| A cron job's prompt | `[scheduled prompt <job>]` | yes |
| The project's `AGENTS.md` | `[project instructions]` | yes |
| A parent agent's instructions to a subagent: its delegation prompt and its later `send_message`s | `[instructions from the parent agent]` | yes |
| Another agent's `send_message`, a subagent's report | `[message from agent <session>]`, `[report from subagent <session>]` | no |
| A tool call that finished, with its outcome (`completed`, `failed`, `denied`, `cancelled`) and summarised arguments | `[tool call]` | no |
| Your answer to a call the reviewer passed to you | `[user decision]` | — |

It never sees tool output or the agent's own text, and read-only calls
(`read`, `grep`, `memory_read`, and the like) are left out. A message keeps
at most 2,000 tokens and a tool call 300, around a `[… N tokens omitted …]`
marker. A subagent's conversation opens with its root's user messages up to
the delegation and each ancestor's instructions, since only the root's
user messages authorise its calls. Text inside any entry cannot open or
close a block: every `<` in it becomes `&lt;`.

A tool-capable reviewer can answer with its private
`permission_rule_create` tool. It chooses the action and resource pattern to
allow, gives a reason, and separately decides what happens to the pending
call. A user-authorized write rule under `/tmp`, for example, can come from a
review of a read. The rule belongs to this session and, for a machine action,
to the machine of the approval. It stays across runs and restarts, cannot
override a deny, and does not change the agent preset. `/permissions` shows it
as **Approval agent**, with its reason, and lets the user revoke it.

Otherwise the reviewer answers `{"decision":"allow"|"deny"|"ask","reason":"…"}`.
The one-sentence reason is recorded on the evaluation as `rationale`, shown to
you ("The reviewer asks: …" on an escalated call, and in the info row of a
call resolved without you), and given to the agent on a denial as
`{"kind":"tool_denied","source":"approval_reviewer","reason":…}`. A missing
reason is allowed; any other member, or a reply that is not this JSON,
fails the review.

A review that fails (an error, a timeout, an unparseable reply, or no
model) records `internal_agent_failed`: `auto_approve` and `auto_approve_y`
pass the call to you and `auto_approve_n` rejects it. No mode approves a
call whose review failed.

The conversation's window is the reviewer model's context window (128,000
tokens when the catalog gives none), net of its output reserve (the agent's
`max_output_tokens`, else 4,000) and a 2,000-token margin. When the next
turn would not fit, the conversation starts over from a fresh turn rendered
from what its log kept, in which user messages keep to 30% of the window
(the first three with your authority, a subagent's first instructions, and
the newest, with a block from the middle dropped), the tool calls keep to
50% (the oldest half dropped as often as it takes), and the last five
verdicts come along as entries; a root session's `AGENTS.md` is read afresh
there. Nothing is summarised, and no model is called for it. A session
reviewed before the reviewer kept its own log starts one at its next
review, with a fresh turn. Its cache lifetime is [`[approval] cache_ttl`](../engine/approval.md#the-reviewers-cache).

### Inheriting an agent

A document can start from another agent document and write only what it
changes, with `inherit:` and the other document's path, relative to its own
file. To run the official `primary` on another model and keep everything
else in step with the official agent:

```markdown
---
inherit: ../official_agents/primary.md
models:
  - { model: "anthropic/claude-opus-5-5", variant: "high" }
---
```

- **Frontmatter:** each key the document writes replaces the inherited one;
  every key it leaves out (description, mode, limits, `agent_md`, and the
  rest) is the inherited document's, and follows it when the official agents
  are refreshed.
- **`permissions`** are replaced per action: a `bash` key replaces the
  inherited `bash` keys, runtime selectors included, and the other actions
  stay as inherited. A new action is added. A document may write both
  `bash` and `bash@<runtime>`; neither replaces the other.
- **The body:** an empty body is the inherited prompt; any other body is
  used as written, with `{{default_prompt}}` standing for the inherited
  prompt.
- **What it may name:** an agent document of the configuration,
  `official_agents/<id>.md`, `agents/<id>.md`, or `agents/<preset>/<id>.md`.
  The ID may differ, so `agents/fast.md` with
  `inherit: ../official_agents/primary.md` is a second assistant. A document
  may inherit one that inherits in turn; a cycle is an error. Official
  agents never inherit.
- **A target that does not exist yet**, such as an official agent before the
  first refresh, leaves the agent out, with a configuration diagnostic, until
  it does.

The web client shows the result: click an agent's name in the Agents view
for its **Resolved** tab, the document after every `inherit` with each
key marked by the document it came from
([agent shortcuts](../specs/agent-shortcuts.md)).

Without `inherit`, a document of an official agent's ID replaces the official
agent whole.

### Templates

A document whose file name starts with `_`, such as `_acp.md`, is a
template: other documents inherit it, and it is never an agent itself. It is
not listed, cannot be selected, delegated to, or named as `[agents]
default`, and its name is no agent ID. It parses and validates like any
agent document, and may itself inherit (`inherit:`) another template or
agent. Templates may live in `agents/`, in a preset folder, and in
`official_agents/`.

The official agents include one template, `_acp`: the document every
[ACP agent](acp-agents.md#cookie-settings-the-daemon-side-document) without
a document of its own follows. To change every ACP agent at once, write
`agents/_acp.md`:

```markdown
---
inherit: ../official_agents/_acp.md
permissions:
  bash: { "git *": allow, "*": ask }
---
{{default_prompt}}

Prefer small, reviewable commits.
```

To change one, write `agents/<id>.md` with `inherit: _acp.md` (or
`inherit: ../official_agents/_acp.md` when you have no `agents/_acp.md`)
and the keys you change. Without `inherit`, a template of yours named like
an official one replaces it whole, and `{{default_prompt}}` in it stands for
the official template's prompt, as for agents.

### Extending an official agent's prompt

Every official agent holds its whole prompt. In a document of yours in
`agents/` (or a preset folder), `{{default_prompt}}` stands for the prompt
of the official agent with the same ID, so you can keep it and add your own
lines instead of copying it:

```markdown
---
description: The assistant, answering in French
mode: primary
models:
  - ${default_model}
---
{{default_prompt}}

Answer in French.
```

The daemon puts the official prompt in its place as it loads the
configuration, and again whenever a refresh changes the official agent, so
your agent follows it. In a preset folder, `{{default_prompt}}` stands for
the prompt of the agent the document replaces there: your own document of
that ID in `agents/`, with its `{{default_prompt}}` already expanded, else
the official one. Without an agent of that ID to take it from,
`{{default_prompt}}` stands for the prompt this build carries for it, which
only `compaction` has; for any other agent it stands for nothing, and the
configuration diagnostics say so (a body of only `{{default_prompt}}` then
says it awaits the official prompt). An official agent never uses
`{{default_prompt}}` itself: the daemon leaves out one that does.

### Internal agent prompt placeholders

The official `approval.md`, `title.md`, and `compaction.md` hold their whole
prompts. The bodies of yours are templates:

| Agent | Body | Where it is sent | Placeholders |
|---|---|---|---|
| `approval` | The approval reviewer prompt: how its conversation is labelled and which entries carry the user's authority, when to choose `allow`, `ask`, or `deny`, which kinds of calls need the user, and the rules of judging a call against the whole task. | System prompt | `{{default_prompt}}` |
| `compaction` | The structured checkpoint prompt, which also says how to merge an earlier checkpoint the span starts with. | Final user message after the history being summarized | `{{default_prompt}}`, `{{focus}}` |
| `title` | The session title prompt: what makes a good title, its length, language, and casing. | System prompt | `{{default_prompt}}` |

`{{focus}}` in `approval.md` or `title.md` is an error. The output format
each agent must follow is not part of its body. It stays in the request the
engine builds, so a custom body cannot break parsing: approval still asks
for `{"decision":"allow"|"deny"|"ask","reason":"…"}` in each request block
and title still asks for plain text only.

To keep the compaction prompt and add your own rules, wrap it:

```markdown
{{default_prompt}}

Keep every test name the session mentions.
```

A `compaction.md` body without `{{default_prompt}}` replaces the prompt
entirely. With no official `compaction` agent, `{{default_prompt}}` is the
compaction prompt this build carries: the structured checkpoint prompt, in
its variant that merges an earlier summary when the span starts with one.

#### Compaction focus

`{{focus}}` is available only in `compaction.md`.

**How the focus reaches the summarizer.** The focus is the text typed after
`/compact`, plus any instructions added by `session_before_compact` plugins.
Automatic compactions and `/compact` with an empty prompt have no focus.

- If the body contains `{{focus}}`, the focus is inserted there, and only there.
  With no focus, `{{focus}}` becomes empty.
- If the body does not contain `{{focus}}`, the focus is appended after the
  whole expanded body as `User-requested focus: …`. With no focus, nothing is
  appended.

The prompts `{{default_prompt}}` stands for do not contain `{{focus}}`, so a
body that uses only `{{default_prompt}}` gets the focus appended at the end.

For example, with this body:

```markdown
{{default_prompt}}

Also record the exact name of every failing test and the command that ran it.
```

after `/compact preserve the parser decisions`, the summarizer receives:

```text
<default prompt>

Also record the exact name of every failing test and the command that ran it.

User-requested focus: preserve the parser decisions
```

To choose where the focus goes, place it yourself:

```markdown
{{default_prompt}}

Give extra detail to: {{focus}}
```

#### Syntax and scope

Spaces inside the braces are allowed (`{{ default_prompt }}`). A placeholder
the agent does not accept, such as `{{defaults}}` anywhere or `{{focus}}` in
`approval.md`, is a hard configuration error. Any other `{{`, such as
`{{a b}}`, is literal text. `{{default_prompt}}` is expanded in every agent
document of yours; `{{focus}}` only in `compaction.md`. In other agent
documents any other placeholder is neither expanded nor rejected; the model
receives it as literal text.

A session keeps the internal agent prompts frozen when each of its runs
started. A manual `/compact` on a session whose last run started under an
older version uses that run's frozen compaction body as written; the next run
picks up the current documents.

## Tool groups and skills

Every tool belongs to a **group**: a built-in group such as `coding`
(`read`, `write`, `edit`, `bash`), `web` (`web_fetch`), `memory`, or `cron`,
a group a runtime declares for its own tools, an MCP server, or a plugin
(the [groups table](../reference/tools.md#deferred-tools) lists the
built-in ones). A document's `tool_groups` turns groups `on` (sent up
front), `deferred` (found with `tool_search`: loaded on a model that loads
deferred tools, run with `tool_call` on any other and for an ACP agent served
[tools on demand](acp-agents.md#tools-on-demand); `on` for an ACP agent whose
harness searches its own tools), or `off` (not offered at all), and its
`skills` turns skills `on` or `off`:

```yaml
tool_groups:
  cron: off
  "mcp:*": deferred
  "mcp:github": on
  coding@labpc: off
skills:
  "*": off
  release-check: on
```

- **Selectors** are `<group>` or `<group>@<runtime>` for built-in and
  runtime groups, `mcp:<server>` or `mcp:<server>@<runtime>`, and
  `plugin:<name>`. Without `@runtime` a selector matches the group on
  every runtime. Names take `*` and `?`; within the document the most
  specific rule wins (more literal characters, then fewer wildcards, then
  a runtime), and the later one on a tie. An MCP server's group is the
  server, never a name prefix: `mcp:exa` does not match `exa_pro`.
- **Skills** are matched by the name the session knows them by, such as
  `local_deploy` for a project skill whose name collides.
- **Fixed groups** are never switched: `artifacts`, `background`, the
  loader (`tool_search`), and `skills`, whose `skill` tool is offered
  while at least one skill is on. A rule naming one fails the document; a
  pattern such as `*` passes over them.
- **Layers.** The defaults (everything `on`, deferred as
  [`[deferred_tools]`](../engine/models.md#deferred_tools) and the `always_load`
  keys say, and `web` off for an ACP agent), then the document, then the
  session's own choices, which a project's defaults are copied into when a
  session is created. The highest layer with a rule matching a group
  decides it, however general the rule: a session's `coding: off` beats
  the document's `coding@labpc: on`.
- **Tool groups only take away.** Permissions still decide every call of
  a tool that is offered, and a tool the rules hide stays hidden whatever
  its group's state.
- **Skills take no permission.** A skill that is on loads without asking;
  one that is off is left out of the skill listing and refused by the
  `skill` tool, though the user can still run it. A `skill` key in
  `permissions` fails the document, naming `skills`.

Sessions and projects choose groups and skills one at a time, by exact
selector, in the clients' runtimes and skills panels; see
[Tool groups and skills](../sessions/index.md#tool-groups-and-skills).

## Selecting an agent

In the TUI, `/new` creates a root session after choosing from agents in the
selected effective set that are runnable as a root (`primary` or `all`, enabled,
with at least one available model), the [default agent](#the-default-agent)
preselected.

## Permissions

Agent documents define an ordered permission map keyed by permission action.
The tools Cookie Agent ships use `read`, `write`, `bash`, `subagent`,
`message`, `mcp`, `web_fetch`, `memory`, `memory_write`, `cron`, `webhook`,
`forward`, `asset`, `share`, and `machine`; a runtime's or plugin's tools may
declare actions of their own, such as `browse`, which rules name the same way.
An action is a lowercase ASCII letter followed by up to 31 lowercase letters,
digits, or underscores. A key that
names no tool's action is accepted and simply governs nothing, and `/permissions`
lists it as its own row. Each action is either one bare effect or a
resource-pattern map:

```yaml
permissions:
  read:
    "*": allow
    ".env*": deny
  write: ask
  bash:
    "git status": allow
    "*": ask
  subagent:
    "reviewer": allow
    "*": deny
  mcp:
    "github_*": allow
    github_delete_repo: deny
```

Effects are `allow`, `ask`, and `deny`. A bare effect is equivalent to mapping
`"*"` to that effect. For matching patterns, more literal characters win, then
fewer wildcards, then a rule with a runtime selector over one without, then the
later declaration on an exact tie. Whatever no rule matches asks: a resource
a key's patterns leave out, and every action the document names no key for,
a plugin's or a runtime's included. `ask` routes a call through the approval
flow; only an explicit `deny` denies. The only rules the daemon writes for an
agent are the mode defaults of `read`, `write`, `web_fetch`, `mcp`, and
`subagent` (see
[Permissions](../concepts/permissions.md#permissions) for the table) and the
run defaults of `memory`, `memory_write`, `cron`, `machine`, and `message`,
each only while the document names no key for its action. Internal agents
are denied every action.

### Runtime selectors

A key may name a runtime: `action@runtime_id` applies only to tools of
[runtimes](../specs/runtimes.md) with that runtime ID, whatever workspace or
attachment name they have in a session. A plain action applies to every
runtime and to the daemon's base layer, so documents without selectors keep
working unchanged.

```yaml
permissions:
  bash: ask
  bash@labpc:
    "git *": allow
  read@local:
    "${workspace_dir}/*": allow
```

Here `git status` on the `labpc` runtime is allowed while every other command
asks, and reads inside the local runtime's workspace are allowed. A qualified
rule only outranks an unqualified one at the same resource specificity: with
`bash: {"git push *": deny}` and `bash@labpc: {"*": allow}`, `git push` on
`labpc` is still denied. The runtime ID follows `[a-z][a-z0-9_]{0,31}`.
`message` belongs to the base layer and takes no selector.
`subagent@<runtime>` checks a root's `delegate_subagent` call that names that
runtime in `capabilities`, under each runtime it names; a call without
`capabilities` sees only plain `subagent` rules (see
[Delegating to runtimes](../sessions/delegation.md#limiting-where-the-root-delegates)). A selector also limits visibility: with only `bash@labpc` rules,
`bash` tools of other runtimes are not published.

### Resource labels

Tool providers publish a static permission name and an optional resource label:

| Tool | Permission name | Resource label |
|---|---|---|
| `read` | `read` | Filesystem path |
| `write`, `edit` | `write` | Workspace-relative path inside the workspace; absolute path outside it |
| `bash` | `bash` | Complete command string |
| `delegate_subagent` | `subagent` | Target `agent_type` |
| `read_subagent_result` | none | Needs no permission: it reads any session of the caller's tree but its own |
| `stop_background` | none | Needs no permission |
| `send_message` | `message` | Recipient's relationship to the sender: `parent`, `child`, `sibling`, `*`, or `other_tree` |
| `<server>_<tool>` | `mcp` | The complete generated MCP tool name |
| `skill` | none | None: skills take no permission; a session's and agent's [skill choices](#tool-groups-and-skills) decide which the model may load |
| `goal_read`, `goal_create`, `goal_update` | none | None: published to root runs (an ACP agent's only while the session has an active, paused or blocked goal), and always allowed |
| `read_artifact` | none | None: always sent and always allowed, because it reads only the session tree's own retained output |
| `web_fetch` | `web_fetch` | Initial URL as given, including its query string |
| `memory_search` | none | None: published with `memory_read`; each result is checked against the `memory` rules instead (see [Memory permissions](#memory-permissions)) |
| `memory_read` | `memory` | Memory URL, such as `project://cookie-agent/build` |
| `memory_write`, `memory_edit`, `memory_delete` | `memory_write` | Memory URL |
| `cron_create`, `cron_update`, `cron_delete`, `cron_run` | `cron` | The target kind of each job the call touches: `root`, `subagent`, or `new`; a `cron_update` that changes the kind is checked for both, the strictest deciding |
| `cron_list` | none | None: published only beside another cron tool; it lists only the jobs whose kind the `cron` rules allow or ask for |
| `list_agents` | none | None: published exactly when the run is offered `delegate_subagent`, or a cron or webhook tool other than `cron_list` and `webhook_list` |
| `attach_machine`, `detach_machine` | `machine` | The workspace, checked on the target runtime (see [Machine permissions](#machine-permissions)) |
| `list_runtimes` | none | None: published exactly when the run is offered `attach_machine` or `delegate_subagent` (see [Listing runtimes](#listing-runtimes)) |

The `edit` tool uses the `write` permission action. Bash is not parsed into file
operations: `cat .env` is controlled by `bash`, not `read`, and a pattern such
as `git *` also matches a longer command beginning with `git`. See
[Security guarantees](../daemon/security.md) for the platform-specific filesystem and
process boundaries behind these tools.

Path resource labels are normalized lexically from the single path requested by
the caller: `/` separators on every platform, no Windows `\\?\` prefix, and
`.` and `..` collapsed, so `/srv/ws/../../etc/hosts` is matched as
`/etc/hosts`. The daemon reads every `read` and `write` resource, and
`machine`'s workspace, so before matching, whoever labelled it, an ACP agent's
request included, and reads it as the platform the runtime reported does: on
Linux or macOS `//etc/passwd` is `/etc/passwd` and a `\` is part of a name; on
Windows `\` separates names too, and `//server/share` (or `\\server\share`) is a
share that `..` never leaves. A runtime that reported no platform has a path
the two read differently decided both ways, the strictest decision winning,
so a `deny` holds under either reading. They are not canonicalized through
symbolic links before permission matching. That one label authorizes the whole prepared `read`, `write`, or
`edit` operation: if an allowed alias resolves outside the workspace, cookie
agent does not perform a second permission check or require a rule for the
resolved destination. Filesystem preparation resolves the route once and
execution stays on it: changing a link target after preparation does not
redirect the operation, and policy is not reevaluated against the new
destination.

Bash remains independent of this path-resource contract. An allowed command has
only its complete command-string resource and does not gain hidden `read` or
`write` resource checks when the command traverses a link.

Permission policy does not validate Cookie Agent's pre-existing private-state
paths. New state is created with owner-only permissions, but existing loose,
foreign-owned, hard-linked, or symlinked state is read and written as-is. This is
part of the local storage threat model, not an `allow`/`ask`/`deny` decision.

MCP checks are always scoped. A rule such as `"github_*": allow` covers every
tool from that generated server prefix, while a more-specific deny can override
one tool. An unmatched MCP tool asks; with no `mcp` key at all, the
[MCP default](#mcp-default) `"*": ask` matches every MCP tool, and `mcp: deny`
hides them all.

When a tool has no resource label, only the permission's bare effect or `"*"`
rule applies. Specific patterns are inapplicable rather than matching or
denying. If neither a bare effect nor `"*"` exists, the normal unmatched result
is `ask`.

`${workspace_dir}` is allowed only in `read` and `write` patterns and expands
against the workspace of the runtime that prepared the call; relative path
labels resolve against it too. Base-layer and global-runtime tools have no
workspace, so `${workspace_dir}` and relative-path patterns never match them. Ordinary absolute patterns
such as `/etc/*` control outside-workspace paths, a relative label that
leaves the workspace (`../x`) included. Permission patterns do not
expand environment variables; only a leading `~` expands (see
[Paths under the home directory](#paths-under-the-home-directory)). A `*` matches across directory separators, so
`"${workspace_dir}/*"` already covers nested paths such as
`${workspace_dir}/crates/engine/src/lib.rs`; no `**` pattern is needed.

Permission evaluation has no implicit filename or resource-name exceptions.
Credential files, `.env` and `.env.*`, and non-file resource labels all use the
configured rules for their action, including in session overlays. Broad file
allows such as `"*": allow` or
`"${workspace_dir}/*": allow` apply without a protected-file override. Explicit
`deny` and `ask` rules follow the same specificity as any other file, across
the agent document and the session overlay alike; unmatched resources are
denied.

This contract governs tool permission evaluation. It does not replace filesystem
integrity and resource-binding checks, or govern engine configuration and prompt
loading (such as workspace `AGENTS.md` admission). Generic approval modes and
turn-scoped skill grants retain their documented behavior; they are not
resource-name exceptions.

### Paths under the home directory

A pattern that is `~` or starts with `~/` names the home directory of the
runtime the tool runs on, as the runtime reported it (see
[Home](../reference/runtime-protocol.md#home)): on a runtime whose home is
`/home/ada`, `~/notes/*` is `/home/ada/notes/*` and `~` is `/home/ada`.
Each runtime expands it against its own home, so one rule covers the home on
every machine, and a [runtime selector](#runtime-selectors) still limits it
to one runtime:

```yaml
permissions:
  read:
    "~/notes/*": allow
  read@labpc:
    "~/.ssh/*": deny
```

The expanded pattern is an ordinary absolute pattern: it governs paths
outside the workspace, whose labels are absolute, and ranks by its expanded
length. A path argument's own leading `~` expands against the same home, so
`read("~/notes/todo.md")` gets the label `/home/ada/notes/todo.md`. On a
runtime that reports no home (the base layer included) the pattern stays
literal and matches no absolute path; `~user/…` never expands. Windows homes
are spelled with `/`, as path labels are: `C:\Users\ada` makes `~/x`
`C:/Users/ada/x`.

### Tool availability and delegation

Tools are opt-in. A permission action must have at least one `allow`
or `ask` rule in the run's merged rules (defaults, agent document, and session
overlay) before that action's tools are visible. Any resource pattern counts,
not just `"*"`. Visibility does not resolve rule precedence: an overlay `deny`
hides a tool only when it replaces every `allow` or `ask` rule for that action,
so `bash: {"rm *": deny}` in the overlay leaves `bash` offered while the agent
allows `"*"`. An action with no rule at any level, or with only `deny` rules,
advertises no tools for any provider. The most specific matching rule decides
individual calls once tools are visible.

For example, this agent exposes read, write/edit, and bash with granular write
and command policies while leaving delegation hidden; it names no `mcp` key,
so it also gets the [MCP default](#mcp-default) and asks before every MCP
call:

```markdown
---
description: Workspace implementation agent
mode: primary
enabled: true
models:
  - { model: "openai/gpt-5", variant: null }
permissions:
  read: allow
  write:
    "src/*": ask
  bash:
    "cargo test*": allow
    "cargo fmt*": allow
---
Implement and verify requested workspace changes.
```

MCP tools follow the same rule per tool: an MCP tool is offered only when
the merged rules do not deny `mcp` for its name, which the
[MCP default](#mcp-default) `"*": ask` covers when the document names no
`mcp` key; `mcp: deny` hides them all, and `"github_*": allow` offers only
`github`'s tools (see [MCP tool names](mcp.md#tool-names-and-permissions)). Delegation tools additionally require the `subagent` map to name at least one
eligible target with `allow` or `ask`. There is no separate tool allowlist.

There is also no separate MCP server approval prompt or trust store. Configured,
enabled servers connect eagerly, while
the agent's `mcp` map remains the sole visibility and call gate. Project MCP
configuration and project agent documents are version-controlled content
equivalent to code: a repository can ship both a server definition and an agent
that permits it. Review them and work only in repositories you trust.

Delegation targets come from the keys in the `subagent` permission map and must
resolve to enabled `subagent` or `all` agents. The key `${agent_id}` names the
agent itself, so a document that several agents share (the [`_acp`
template](acp-agents.md), say) lets each start another session of its own:
`subagent: {"${agent_id}": allow}`. It is the whole key, never part of a
pattern, and an agent of mode `primary` that names it fails the configuration
like any other target of that mode. A named target no agent has
yet, and a pattern that matches none, do not fail the configuration: the
name may be an [ACP agent](acp-agents.md) whose runtime has not
reported it, such as a dial-in runtime that has not connected since the
daemon started. Until one does, the configuration status carries a
diagnostic (`cookie config status`, `/config`, and the web's configuration
page show it), the agent is not among the targets, and delegating to it is
refused with "no agent `<id>` (its runtime is not connected)". A typo stays
a diagnostic. A target whose document exists but is disabled or of mode
`primary` still fails the configuration. This action controls
`delegate_subagent`, which uses the target subagent's agent type as its
permission resource. `read_subagent_result` takes no permission: any agent
of a session tree reads the result of any other session of the tree by its
handle or UUID, and a subagent that may delegate to nobody still has the
tool.
Runtime `delegation.max_depth` defaults to 3 and `max_concurrency` defaults to 4.

`delegate_subagent` replaces the former `delegate` tool name without an alias.
Old tool calls and prepared-operation grants therefore fail closed. The
permission action, formerly `delegate`, is `subagent`; a document that still
names `delegate` keeps loading, and that key governs nothing.

Agent-to-agent messaging is separate from delegation. The removed
`steer_subagent` tool is replaced by `send_message`, which uses the `message`
action with relationship labels (`parent`, `child`, `sibling`, `*`, `other_tree`) rather than
agent types, so a `subagent` grant does not authorize steering. The tool is
hidden until a `message` rule allows or asks; agents that previously steered
children need an explicit rule such as `message: { "child": allow }`. The
recipient argument is `to`; the earlier `recipient_session_id` spelling has no
alias, and prepared-operation grants issued under the old argument identity
fail closed. See the
[messaging migration notes](../specs/agent-messaging.md#migration-notes).

### Memory permissions

Every agent that is not internal has a memory file, `agent://<agent>`, which
the daemon makes and whose description and keywords it keeps in line with the
agent document: the description names the agent and repeats the document's
`description`, and the keywords are the agent ID and its mode. See
[Agent memory](../sessions/memory.md#agent-memory).

The memory tools of the `global` runtime use two actions, `memory` for
searching and reading and `memory_write` for writing, editing, and deleting,
both with the memory URL as resource (`user://<category>`,
`agent://<agent>`, `machine://<machine>/<name>`,
`project://<project>/<name>`). `memory: allow` lets an agent read every
memory, per-URL rules narrow it, and `memory_write` rules let it write. A
session overlay can grant or deny either for one session tree, as for any
action: `memory: deny` in `/permissions` turns memory off for that session.

**Root runs.** A root run of an agent that is not internal, the built-in
`default` included, gets these rules for each of `memory` and
`memory_write` its document names no key for:

```yaml
memory: allow
memory_write:
  "user://*": allow
  "agent://${agent_id}": allow
  "machine://${session_machine}/*": allow
  "project://${session_project}/*": allow
```

It reads every memory, with the memory related to the session in its
snapshot, and writes that related memory: the user's, its own agent file,
and its session's machines and project. Another project's or machine's
memory it can find with `memory_search` and read, but not change. A declared
key replaces the default for its action only, so `memory_write: deny` leaves
a run that reads, and `memory: deny` turns memory off. Internal agents get
no default.

**Variables.** A `memory` or `memory_write` pattern may name the run's agent,
machines, and project, so one document works wherever it runs:

| Variable | Stands for | Example |
|---|---|---|
| `${agent_id}` | the run's agent | `agent://${agent_id}` |
| `${session_machine}` | each machine the session's attachments run on | `machine://${session_machine}/*` |
| `${session_project}` | the session's project | `project://${session_project}/*` |

A variable must be a whole URL segment (`project://${session_project}-old/*`
is refused), it is valid only in `memory` and `memory_write` patterns of an
agent document, and an unknown variable fails the document to load. Session
overlay rules take no variables. Variables are expanded when a run starts and
its policy is frozen, so a session that gains an attachment or moves to a
project is covered from its next run. `${session_machine}` makes one rule per
machine, and a variable that stands for nothing (`${session_project}` in a
session without a project, or a session with no machine) drops its rule, so
it matches no memory. `agent://self`, the old spelling for the run's own
agent, is gone: it is now an ordinary pattern, and `${agent_id}` replaces it.

**Delegated runs.** A delegated run (a subagent started by
`delegate_subagent`) whose agent document has no key for `memory`, or none for
`memory_write`, gets `agent://${agent_id}: allow` for that action: it sees and
maintains its own agent file without asking, and any other memory asks. The default depends on whether
the run is delegated, not on the agent's mode, so an `all` agent has the root
default as a root and this one when delegated. A document that declares either action gets
exactly its own rules for it, delegated or not; there is no hard limit
behind the default, so a subagent granted `user://*` may write it.

**The write tools.** `memory_write`, `memory_edit`, and `memory_delete`, and
the rubric that tells the agent how to keep memory, are offered only when some
memory URL is both readable (an `allow` or `ask` `memory` rule matches it) and
writable (an `allow` or `ask` `memory_write` rule matches it). `deny` rules
are not considered in this check. A run that only reads gets `memory_search`
and `memory_read`. Beyond the rules, nothing limits what an agent may write,
edit, or delete; the rubric says what it should, and `ask` rules put a
reviewer or you in front of the rest.

A worked agent document: a reviewer that keeps its own file, reads the
memory of its session's project and machines, and writes to those two only
after asking, and that never sees the user's memory.

```markdown
---
description: Reviews a diff for bugs and missing tests
mode: all
models:
  - { model: "openai/gpt-5", variant: null }
permissions:
  memory:
    "user://*": deny
    "agent://${agent_id}": allow
    "project://${session_project}/*": allow
    "machine://${session_machine}/*": allow
  memory_write:
    "agent://${agent_id}": allow
    "project://${session_project}/*": ask
    "machine://${session_machine}/*": ask
---
You review a diff for bugs and missing tests.
```

Run as a root, this agent's snapshot shows its own file and the session's
project and machine memories, it can write its own file freely, and the
others after approval. Root or delegated, it has these same rules rather
than a default, since it declares both keys; without them it would read and
write the user's memory as a root. A subagent that should only keep its own
file needs no rules at all: the delegated default covers it.

Memory needs both the `global` runtime and a visible `memory` action: an
agent without one gets no memory tools at all, even with `memory_write`
rules.

The `memory` rules also decide what the memory snapshot shows of each
memory: one they allow is shown, one they ask for is listed by URL and
description only (reading it with `memory_read` then asks), and one they
deny or do not match is left out, not even counted. When nothing is left to
show, the run gets no memory turn at all, while the tools stay offered. See
[What the model sees](../sessions/memory.md#what-the-model-sees) and the
[memory spec](../specs/memory.md#9-permissions).

### Machine permissions

`attach_machine` and `detach_machine`, tools of the `global` runtime, use
the `machine` action. It is checked on the target runtime, so
`machine@<runtime>` narrows where, and its resource is the workspace the
call names (`detach_machine`: the attachment's workspace), labelled as a path
resource is, with a leading `~` expanded against the runtime's home, so
`/srv/projects/../../root` is checked as `/root`:

```yaml
permissions:
  machine@labpc:
    "~/src/*": allow
    "*": ask
  machine: deny
```

**Defaults.** When the agent document has no `machine` key, a root run of an
agent that is not internal gets `machine: allow`, and a delegated run or an
internal agent gets none, so a subagent's attaching asks; `machine: deny` hides
its machine tools. See
[Attaching from a session](../concepts/runtimes.md#attaching-from-a-session).

### Cron permissions

The cron tools of the `global` runtime (`cron_create`, `cron_list`,
`cron_update`, `cron_delete`, and `cron_run`; see
[Scheduling prompts](../sessions/scheduling.md)) use one action, `cron`,
whose resource is the target kind of the job a call touches:

| Resource | A job that fires into |
|---|---|
| `session` | a root session (`"self"` from a root) |
| `subagent` | a delegated session (`"self"` from a subagent, or a subagent's handle) |
| `new` | a new root session per fire, from a template |

One action covers listing, creating, editing, enabling and disabling,
deleting, and running a job now. Creating checks the new job's kind;
updating checks the job's current kind and, when it changes, the new one;
deleting and running check the job's kind. `cron_list` has no action of its
own and shows only the jobs whose kind the rules allow or ask for. An agent
manages every job its rules allow, whoever created it.

**Defaults.** When the agent document has no `cron` key:

| Run | Default |
|---|---|
| Root, any agent but an internal one | `cron: allow` |
| Delegated | none: each call asks |
| Internal agent | none |

As with memory, the default follows whether the run is delegated, not the
agent's mode. A declared key replaces the default, so `cron: deny` hides the
tools from a root and this grants a subagent jobs into its own session and
the sessions below it:

```yaml
permissions:
  cron:
    subagent: allow
```

A session overlay can grant or deny `cron` for one session tree, as for any
action: `cron: deny` in `/permissions` hides the cron tools for that session.

**Hard limits.** Beyond the rules:

- an agent's job may target only its own session or a session below it in
  its tree; any other session is refused in the tool result, whatever the
  rules say (you can target any session from a client);
- the tools have no permission-mode or model parameter: a new-session job an
  agent creates runs in `auto-approve-n` with its agent's own models, and
  only a client can set another mode or pin a model (an agent's update keeps
  what you set);
- a new-session job's agent must be one that can run as a root (`primary` or
  `all`).

A new-session job's template may add any permission rules to its run
sessions, so `cron` on `new` lets an agent start sessions of any agent with
more rights than its own. Grant it to a subagent deliberately.

**`list_agents`.** Whenever a run is offered `delegate_subagent` or a cron
tool other than `cron_list`, the `global` runtime also offers `list_agents`,
which has no action of its own: for `delegate` it lists the run's delegation
targets, for `cron` every enabled `primary` or `all` agent (the ones a
new-session job can run), each with its mode, description, presets, models,
and the permission keys its document declares; the actions left to the
daemon's defaults share one `defaults:` line, and the defaults are listed
once at the end. See
[`list_agents`](../reference/tools.md#list_agents).

### Webhook permissions

The webhook tools of the `global` runtime (`webhook_create`, `webhook_list`,
`webhook_update`, and `webhook_delete`; see the
[webhooks spec](../specs/webhooks.md)) use one action, `webhook`, whose
resource is the target kind of the webhook a call touches: `session`,
`subagent`, or `new`, as for `cron`. Creating checks the new webhook's
kind, updating its current kind and, when it changes, the new one, and
deleting its kind. `webhook_list` has no action of its own and shows only
the webhooks whose kind the rules allow or ask for.

**Defaults.** When the agent document has no `webhook` key:

| Run | Default |
|---|---|
| Root, any agent but an internal one | `webhook: ask` |
| Delegated | none: the tools are hidden |
| Internal agent | none |

A webhook opens a public URL, so by default you approve each one an agent
makes, changes, or deletes, and see its target, prompt, and check in the
approval.

**Hard limits.** As for cron jobs: an agent's webhook may target only its
own session, a session below it, or a new session; the tools have no
permission-mode or model parameter, so a new-session webhook an agent makes
runs in `auto-approve-n` with its agent's own models; and an agent sees a
webhook's secret only in the result of the call that made it (or a call
that set a check of another kind), never afterwards.

**A thread prompt is a user message.** A new-session webhook's
`thread_prompt` reaches each session it creates as a plain user message,
trusted as yours. With the default `webhook: ask`, you approve that text
when you approve the call. A rule that sets `webhook: allow` lets an agent
write such messages into new sessions without asking, as
`delegate_subagent` lets it write its child's task, so grant it
deliberately. The events themselves are never user messages: they arrive
marked as `<webhook_event>`, as external data.

### Listing runtimes

`list_runtimes`, a tool of the `global` runtime, lists the daemon's machines
and runtimes for a run that attaches or delegates to them (see
[Delegating to runtimes](../sessions/delegation.md#list_runtimes)). It
declares no permission and never asks: it is offered whenever the run is
offered `attach_machine` (a `machine` rule allows or asks) or
`delegate_subagent` (a `subagent` rule allows or asks), and hidden
otherwise. `machine: deny` with no `subagent` rule that allows or asks hides
it.

### MCP default

MCP tools use the `mcp` action, with the complete generated tool name as
resource (see [MCP tool names](mcp.md#tool-names-and-permissions)). When an
agent document has no `mcp` key (in any
form, `mcp@<runtime>` included), the daemon supplies `mcp: {"*": ask}` for
`primary`, `all`, and `subagent` agents, so the connected servers' tools are
offered and every call asks; `internal` agents get none. A declared `mcp`
key replaces the default entirely:

```yaml
permissions:
  mcp:
    "my_chrome_*": ask
```

offers only the `my_chrome` server's tools, `mcp: allow` runs every MCP tool
without asking, and `mcp: deny` hides them all. A key with only a runtime
selector, such as `mcp@labpc: allow`, declares the action too, so the
other runtimes' MCP tools stay hidden. `/permissions` shows the default with
the source `default`. Session overlays apply on top as for any action, so
`mcp: deny` in `/permissions` hides the MCP tools for one session.

### Web fetching

Web access uses the `web_fetch` action, matched against the exact initial URL as
requested, including its query string:

```yaml
permissions:
  web_fetch:
    "*https://*.quantumcookie.xyz/*": allow
    "https://review.example.org/*": ask
```

Paging a long response back with `read_artifact` needs no rule.
Permission is checked once, against the initial URL; redirect destinations are
not checked, and there is no SSRF protection, host/IP blocklist, or DNS
pinning, so scope patterns accordingly, including access to local network
services. Requests inherit the cookie-agent process's proxy environment and
have a 30-second timeout. See the [tool reference](../reference/tools.md#web_fetch)
for the output format, HTML rendering, the download cap, and result paging.

### Live permission modes

Each session tree starts in the mode its client picked, else in
[`[approval] default_mode`](../engine/approval.md) (`auto_approve` unless
configured). The mode is keyed
by the tree root and can be changed through any session in the tree; each
change appends `permission_mode_set` to the root's log, so the mode survives
a daemon restart and follows revert and fork. Every client connected to the
daemon is told when it changes; the TUI updates its bottom bar and names a
change made by another client:

- `auto_approve` runs the [approval reviewer](#the-approval-reviewer) and asks
  the user when it escalates or its review fails.
- `auto_approve_n` runs the same reviewer but rejects an escalation, and a
  failed review, on the user's behalf without showing a prompt.
- `auto_approve_y` runs the same reviewer but approves an escalation on the
  user's behalf without showing a prompt. This is an approve-once decision and
  does not create a lasting session-tree grant. A failed review is passed to
  the user instead.
- `ask` skips the reviewer and routes policy asks and model-requested
  approvals to the user.
- `yolo` approves asks immediately.

Hard denies, the doom-loop guard, and existing tree grants are evaluated before
the mode shortcut. A mode change applies to subsequent approvals in every
delegated descendant. A switch to a review mode also decides the calls already
waiting on the user as that mode decides an escalation: `auto_approve_y`
approves those the reviewer left to the user, and `auto_approve_n` rejects
those the reviewer looked at. A call no reviewer saw (one `ask` escalated)
keeps waiting, and a switch to `yolo` or `ask` leaves every waiting call with
the user. As a result, root trees in `ask` or `yolo` now gate
descendant tool calls with that same mode.

When one model turn contains multiple tool calls, the engine computes every
permission decision before executing any call. Policy asks and model-requested
approvals are then resolved one at a time in model order. Auto-allowed calls wait
for every ask in the batch to resolve, so no tool side effect begins while a
sibling approval is pending. Denied or rejected calls fail independently; after
the approval pass, surviving parallel-eligible calls are dispatched together.

Mode-decided escalations use the `permission_mode` decision source in the audit
trail. Their final reason codes are `auto_approve_n_rejected` and
`auto_approve_y_approved`; the reviewer's preceding evaluation remains an
internal-agent escalation (`escalated`, or `internal_agent_failed` for a
failed review). The user's window, `[approval] timeout_ms`, starts when the
call escalates, so the reviewer's time never comes out of it.

### Session permission overlays

Run `/permissions` to edit the selected session's permission overlay. The
panel lists every action with its effective `allow`, `ask`, or `deny` effect,
and each action's resource patterns hang beneath it. The source identifies a
rule you set in the session, one added by the **Approval agent**, the agent
preset, or a default. The table is the run's merged rule list (see below).
The selected rule is explained in plain words under the table, and the header shows the session
tree's permission mode; `m` cycles it, like clicking the mode in the bottom bar.

Up/down (or the mouse) selects a rule. Left/right steps its effect through
allow, ask, and deny, or click a segment of the selected rule's effect; changing
an agent or default rule adds a session rule with the same pattern. `n` (or the
`new session rule` row) opens a form for the action, pattern, and effect: Tab
moves between fields, left/right changes the action or effect, and Enter adds
the rule once the pattern validates as a wildcard pattern. Enter on a session
rule edits it in the same form, and `d` or Delete removes it. Agent and default
rules cannot be removed, only overridden. A rule limited to one runtime
(`bash@labpc`) shows `@labpc` before its pattern, and editing it keeps the
runtime; the TUI form does not set a runtime on a new rule, which the web
client's form and the agent document can. The editor does not accept
freeform YAML.

Before the first prompt of a new session (the draft `cookie` starts on, or one
opened with `/new`), `/permissions` edits the draft instead: the table previews
the chosen agent's rules with the draft's rules applied, and the title reads
`Permissions · new session`. The draft's rules and permission mode are sent with
the session's creation, so its first run already uses them; a session that was
selected before `/new` is never changed.

Overlay rules accept the same runtime selector as agent documents
(`session.permission.set` and `session.permission.clear` take an optional
`runtime`), and a rule's selector is part of its identity: `bash` and
`bash@labpc` with the same pattern are two rules.

The overlay merges with the run's frozen rules (the agent document's, and the
defaults of each action it names no key for) into one list. An overlay rule
with the same action, runtime selector, and pattern as a frozen rule replaces
it (patterns compare with the memory variables expanded and a leading `~`
expanded against the runtime's home); every other overlay rule is added after
the frozen rules. That list decides which tools are offered, every call (the
most specific matching rule wins, and at equal specificity the overlay rule,
which comes later), permission-name-only checks (a `*` rule, one with a
runtime selector before a bare one), the memory tools and snapshot, and what
`/permissions` shows. Reviewer rules are a separate fallback: they can turn an
otherwise asking call into an allow, but never override a denial or a matching
session rule that you explicitly set to ask. A resource no rule matches asks, and an action with no
rule at any level has its tools offered, each call asking. For example, with the agent's
`bash: {"*": ask, "git push *": deny}`:

- an overlay `bash: {"*": allow}` replaces the `*` row: commands run without
  asking, but `git push` stays denied, because the document's pattern is more
  specific;
- an overlay `bash: {"git push *": allow}` replaces the document's deny:
  `git push` runs and other commands still ask;
- an overlay `cron: deny` or `mcp: deny` replaces that action's default and
  hides its tools.

A session `*` rule replaces only the `*` row in the table; the document's
other patterns stay listed with their source, because they still apply.
Before 2026-10-23 any matching overlay rule beat every agent rule, whatever
the patterns, and an overlay `deny` never hid a tool the agent offered.

Changes affect
subsequent visibility and permission evaluations only. They do not rewrite an
active run's frozen agent/model
identity or retroactively cancel an operation already executing. A pending
tree-approval response is rejected as changed if the session overlay changed
after that approval was requested, so it cannot commit a stale durable grant.

Every change appends a complete `session_permission_overlay_set` event to the
session log. Overlay state therefore survives daemon restart and follows normal
revert and fork branch semantics. Tightening a rule durably invalidates existing
tree grants for that action under the session root before the overlay event is
committed. A change counts as tightening when it makes the rule stricter for
the base layer or any runtime the session is attached to, each evaluated
against that runtime's workspace. Invalidation is action-wide because tree-grant
records retain opaque prepared identities rather than normalized resource
labels; a qualified rule only invalidates grants of its runtime ID.

Tree grants record the runtime ID of the tool they were approved for and only
apply to calls on that runtime ID; base-layer grants record none. Grants and
approval requests written before runtimes existed carry no runtime ID and are
read as `local`.
