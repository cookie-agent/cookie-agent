# Consistent tool, parameter, and permission names

Status: **implemented** (2026-12-06; 9ae7eb39e), all three phases, with
the user's decisions of 2026-12-06 in [section 9](#9-decisions): the tool
surface (no protocol change), permission names with history format 4, and
client protocol 2.0.0 for the cron and webhook wire names. No `config.toml`
key changes.

## 1. Problem

A scan of every built-in tool, the coding runtime's (`read`, `write`,
`edit`, `bash`, `webfetch`) and the daemon's own, found the names grown one
feature at a time:

- **Two word orders.** Tool families put the noun first (`cron_create`,
  `forward_list`, `memory_read`), except the asset tools (`write_asset`,
  `list_assets`), so `forward_delete` sits beside `delete_asset`.
- **Mixed verbs.** `goal_get` and `get_subagent_result` say *get* where
  every other reader says *read*; `goal_set` creates where the others say
  *create*. `webfetch` alone runs two words together.
- **The ID parameter has a different name in each family**: `id` (cron,
  webhook), `forward`, `asset`, `url` (memory), `session_id`,
  `resume_session_id`; and the values differ too: `fw_…`, `asset_…`,
  `job_…` carry a prefix, cron and webhook IDs do not.
- **One concept, two names.** Steer-or-queue is `delivery` (default
  `queue`) in the cron and webhook tools and `mode` (default `steer`) in
  `send_message`; a display label is `name` (80 characters) for jobs and
  webhooks and `title` (96, or 200) everywhere else; a body is `content` in
  `write` and `body` in `memory_write` and `send_message`.
- **The list filter's words differ from the create words.** `cron_list`'s
  `target` takes `"session"` for a root session, where `cron_create` says
  `"self"`; the webhook tools reuse an enum named `CronTargetKind`;
  `list_agents(for: "cron")` is also the way to pick a webhook's agent.
- **A string sentinel.** `share_link`'s `expires_in` is
  `"1d" | "7d" | "30d" | "never"`, while `forward_create` says
  `expires_in_hours`, 0 or less for never; every other limit is an integer
  with 0 or less meaning no limit.
- **`limit` means three things**: `uint` with a minimum of 1 in the paged
  readers, `uint32` in `get_subagent_result` and `memory_search` (1 to 25),
  `int64` with 0 or less meaning *every match* in `tool_search`.
- **Undeclared defaults**: `transfer`'s `overwrite` and `write_asset`'s
  `machine` state theirs only in prose.
- **Schemas looser than the parsing.** `filter`, `verify`, and
  `thread_key` are the protocol's information types (`WebhookCondition`,
  `WebhookVerify`, `WebhookValueSource`), whose schemas allow unknown
  members, as does the `{new: …}` wrapper of `target`. The tools refuse
  them anyway (section 4.3), but the model is not told.
- **Permission names follow no rule**: `list_runtimes` is a tool's name,
  `attach` and `delegate` are verbs, `webfetch` runs words together, and
  listing needs the family's permission for forwards and assets
  (`forward_list` can ask for approval just to list) but none for cron jobs
  and webhooks.

## 2. Goals and non-goals

Goals:

- one rule for tool names, parameter names, and permission names, written
  in `AGENTS.md` so new tools follow it (section 3);
- every built-in tool and permission renamed to fit it, in one pass;
- sessions, agent documents, and stored data from before keep working.

Non-goals:

- tool group names (`assets`, `web`, `forwards`, `cron`, …) and the
  `tool_groups` keys of agent documents: unchanged;
- MCP and plugin tools, which their servers name;
- tool names in stored session logs: a log keeps the names its model saw
  (section 6.3);
- `bash`'s millisecond `timeout` and cron's `{"in": "20m"}`, which suit
  their uses.

## 3. The naming rules

**Tools.**

1. Names are `snake_case`; words are never run together (`web_fetch`).
2. A **family** of tools over one kind of thing is `<noun>_<verb>`, the
   noun singular: `cron_create`, `asset_list`, `memory_read`.
3. A **lone tool** is a verb (`read`, `transfer`) or `<verb>_<noun>`
   (`attach_machine`, `send_message`, `read_artifact`).
4. Verbs: `read` for whatever returns one thing's content (never `get`),
   `list`, `create` for something new (never `set`), `update` to change
   members, `edit` for an exact text replacement, `write` to create or
   replace a whole thing, `delete`, `run`.

**Parameters.**

5. The parameter that names an existing thing is called after the thing:
   `cron`, `webhook`, `forward`, `asset`, `memory`, `artifact`,
   `subagent`, `job`. Never `id` or `<noun>_id`.
6. A handle carries its kind as a prefix: `cron_…`, `wh_…`, `fw_…`,
   `asset_…`, `job_…`.
7. One concept has one name everywhere: `mode` (`steer`/`queue`), `title`
   (a display label, at most 96 characters), `content` (text a call
   stores or sends), `machine`, `path`, `background`, `offset`, `limit`,
   `expires_in_hours`.
8. A limit (a count, a size, a duration) is an integer where 0 or less
   means no limit, or the most the tool allows; never a string sentinel.
9. Every optional parameter with a fixed default declares it in the schema;
   a default that depends on the session (such as `asset_write`'s machine)
   is stated in the description.
10. Tool arguments are strict at every depth: unknown members are refused.

**Permissions.**

11. An action is one `snake_case` noun naming the area its tools work in:
    the family's noun (`cron` for `cron_*`), or for a lone tool its name or
    the thing it makes (`bash`, `web_fetch`, `share`). Never a verb phrase
    or another tool's name (`list_runtimes`).
12. The resource says what a call touches or does: a path, a command, a
    URL, a target kind, or an operation.
13. Where reading is granted apart from changing, the changing half is
    `<area>_write` (`memory_write`).
14. One exception: the file actions `read` and `write` are verbs, because
    their resource is the path.
15. A family's listing tool declares no permission of its own: it is
    offered whenever another tool of the family is, never asks, and shows
    only what the session's rules allow or ask for.

## 4. Phase 1: the tool surface

No protocol change: tool specs are values on the wire.

### 4.1 Tool names

| Now | After |
|---|---|
| `write_asset` | `asset_write` |
| `read_asset` | `asset_read` |
| `list_assets` | `asset_list` |
| `delete_asset` | `asset_delete` |
| `goal_get` | `goal_read` |
| `goal_set` | `goal_create` |
| `get_subagent_result` | `read_subagent_result` |

Every other tool keeps its name; `webfetch` becomes `web_fetch` in phase 2,
with its permission. Descriptions, tool instructions, the
system prompt sections, skills, and docs that name a tool follow; so do
the ACP bridge's default hidden tools and the clients' tool rows (section
6.3). `forward_delete`'s description says "Delete a forward".

### 4.2 Parameters

| Tools | Now | After |
|---|---|---|
| `memory_read`, `memory_edit`, `memory_delete`, `memory_write` | `url` | `memory` (the value is still the memory URL) |
| `memory_write`, `send_message` | `body` | `content` |
| `cron_update`, `cron_delete`, `cron_run` | `id` | `cron` |
| `webhook_update`, `webhook_delete` | `id` | `webhook` |
| `read_subagent_result` | `session_id` | `subagent` |
| `delegate_subagent` | `resume_session_id` | `resume`, then removed (D13) |
| `send_message` | `mode` | removed: every message steers (D13) |
| `cron_create`, `cron_update`, `webhook_create`, `webhook_update` | `delivery` | `mode` (defaults unchanged: `queue`; `send_message` keeps `steer`) |
| `cron_create`, `cron_update`, `webhook_create`, `webhook_update` | `name` | `title` (80 characters until phase 3 makes every title 96) |
| `cron_list`, `webhook_list` | `target: "session"` | `target: "root"` (`root`, `subagent`, `new`) |
| `list_agents` | `for: "delegate" \| "cron"` | adds `"webhook"`, the same agents as `"cron"` |
| `share_link` | `expires_in: "1d" \| "7d" \| "30d" \| "never"` | `expires_in_hours`: integer, default 168, 0 or less never |
| `read`, `read_artifact`, `asset_read`, `memory_read`, `read_subagent_result` | `limit`: `uint`/`uint32`, at least 1 | `limit`: `int64`, default 2000, 0 or less as many as fit in one page |
| `memory_search` | `limit`: 1 to 25 | `limit`: `int64`, default 10, at most 25, 0 or less 25 |
| `transfer` | `overwrite` | declares `"default": false` |

`stop_background(job)`, `send_message(to)`, `read_artifact(artifact)`,
`forward_*(forward)`, `asset_*(asset)`, and `share_link(asset)` already fit
rule 5.

The tool surface review of 2026-12-15 found that `stop_background(job)`
also took a subagent's session ID, against rule 5, and that
`delegate_subagent`'s `agent_type` named what cron and webhook targets call
`agent`. It renamed them:

| Tools | Then | After |
|---|---|---|
| `stop_background` | `job`, a job ID or a subagent's session ID | exactly one of `job` (a job ID) or `subagent` (a session ID); a subagent's stopped turn reports `stopped`, as a stopped call does |
| `delegate_subagent` | `agent_type` | `agent` |
| `list_agents` | `for: "delegate"` | `for: "subagent"` |

Until phase 3, the cron and webhook tools still show and take bare IDs; the
`cron_`/`wh_` prefixes come with the wire change.

### 4.3 Strict arguments, strict schemas

The cron, webhook, and forward create and update tools already refuse
unknown members at every depth (`parse_args_strict` checks the arguments
against their schema), but published the plain schema, whose protocol
types (`WebhookCondition`, `WebhookVerify`, `WebhookValueSource`, the
`{new: …}` wrapper) say nothing of it. They publish `strict_schema`, which
closes every object, so the model sees what is refused.

### 4.4 Listing tools

By rule 15, `forward_list` and `asset_list` stop declaring `forward` and
`asset`: each is offered when another tool of its group is, never asks,
and lists what the session may read under that action. `cron_list` and
`webhook_list` already work this way. `list_runtimes` moves in phase 2.

### 4.5 `AGENTS.md`

A *Tool and permission names* section states the rules of section 3 in
full, with the schema rules the tool reference test enforces (1-based and
negative offsets, described parameters, no extension keywords), and makes
checking every added or changed tool, parameter, and permission action
against them a required step before every push (the user's request of
2026-12-06); the Commits section points to it.

## 5. Phase 2: permission names

### 5.1 Renames

| Now | After | Covers |
|---|---|---|
| `webfetch` | `web_fetch` | `web_fetch` (the tool `webfetch` is renamed with it, in the coding runtime and the global runtime's fallback, and in `hide_tools` defaults) |
| `delegate` | `subagent` | `delegate_subagent`, `read_subagent_result`, `list_agents(for: "delegate")`; the resource stays the agent's name |
| `attach` | `machine` | `attach_machine`, `detach_machine`; the resource stays the workspace, checked on the target runtime |
| `list_runtimes` | (none) | `list_runtimes` declares no permission; it is offered when `machine` or `subagent` is allowed or asks for the session |

`read`, `write`, `bash`, `mcp`, `message`, `memory`, `memory_write`,
`cron`, `webhook`, `forward`, `asset`, and `share` keep their names
(`share` is a noun: a share). The daemon's defaults, the permission
documentation, the clients' permission editors and suggestions, and every
test follow. `PermissionAction::LIST_RUNTIMES` and `ATTACH` go;
`MACHINE` and `SUBAGENT` replace them.

### 5.2 History format 4

Session logs hold rules with the old names: agent snapshots in
`run_started`, `session_permission_overlay_set`, and approval grants (525
of the logs on the one install). History format 4 ships
`crates/engine_store/src/events/convert/v3_to_v4.rs`, a pure function over
the JSON lines that, in every object with an `action` member and an
`effect` or `resource` member, rewrites `webfetch` to `web_fetch`,
`delegate` to `subagent`, and `attach` to `machine`, and drops rules whose
action is `list_runtimes`. Nothing else in a line changes. A golden
`history/4/` recording joins the older formats.

The ACP scenario's golden recorder had stopped working before format 4,
on `main` too: the agent's own wake came 0.3 s after a turn, while the
session's run was still open, which takes the wake in instead of recording
it. It now wakes after 1.5 s, and `history/4/` holds every scenario.

Recording it surfaced a bug the format-3 ACP tree never reached: after a
checkpoint with `context_fresh` (an agent switch's handoff, which keeps no
recent tail), assembly from the whole log still put the earlier
`memory_loaded` before the conversation, while assembly from the model
context did not. `latest_memory_position` now skips a snapshot at or before
what a fresh checkpoint in the latest run summarized, as `AGENTS.md` already
did; `STATE_VERSION` rises to 14 with the new golden digest. Tests that read
the newest golden trees by session ID follow format 4's IDs; the two that
need a checkpoint pinning what precedes its window (a current build's
checkpoint composes the context afresh and pins none) read format 3's
`coding` log converted. The format-4 trees keep no session `state.json`,
as format 3's did not.

`crons.json` and `webhooks.json` hold permission rules in their new-session
templates. They are not migrated (only session logs are); none on the one
install holds a rule.

### 5.3 Authored documents

Configuration is never migrated, and actions stay free-form labels the
daemon keeps no list of. Agent documents and `config.toml` that name a
retired action keep loading; the rule matches nothing. The user's own
files (`~/.cookie-agent/agents/`, `config.toml`) are checked and edited by
hand in the same change; none names a retired action today.

### 5.4 The official agents

`cookie-agent/agents` (`primary`, `_acp`, `explore`, `worker`) changes
`delegate` to `subagent`, `attach` to `machine`, and drops
`list_runtimes`. Its push waits until the daemon built from phase 2 is
installed, since a daemon refreshes the official agents within a day and an
older one would not know the new names (`requires_cookie` removes an agent
an older daemon cannot use rather than keeping its old version).

### 5.5 Skills

A skill's `allowed-tools` names tools as other agents do: `WebFetch` keeps
granting `web_fetch`, as `Edit` grants `write`.

### 5.6 Older runtimes

A runtime built before phase 1 (a dial-in or template runtime on another
machine) still offers `webfetch` under the `webfetch` permission. Its tool
works but asks, since no rule names it, until that runtime is updated. The
runtime protocol does not change.

## 6. Phase 3: client protocol 2.0.0

### 6.1 The breaking change

The cron and webhook methods (`crons.*`, `webhooks.*`, client surface
only) take the tool vocabulary:

- `name` becomes `title`, at most 96 characters (`CRON_NAME_MAX_CHARS` and
  `WEBHOOK_NAME_MAX_CHARS` go; one `TITLE_MAX_CHARS` of 96 serves cron
  jobs, webhooks, new-session titles, assets, forwards, and `<attach
  title>`);
- `delivery` becomes `mode`;
- `CronTargetKind` becomes `TargetKind`, its `session` value `root`; it is
  also the resource of the `cron` and `webhook` actions, so a rule on
  `session` becomes one on `root` (none exist on the one install);
- cron job IDs carry `cron_` and webhook IDs `wh_` on the wire, in the
  clients, and in the CLI; nothing accepts the bare form.

Renames are breaking, so `CLIENT_PROTOCOL_VERSION` becomes **2.0.0**, the
first major since the freeze. Clients of 1.x no longer connect: a TUI built
before phase 3 on another machine, and a web page cached from an older
daemon until it reloads. The IDs also appear in session events
(`SessionCron.job_id`, `SessionWebhook.webhook_id`, a checkpoint's and a
cache plan's `job_id`), which cross the plugin surface and stored history,
so `PLUGIN_PROTOCOL_VERSION` becomes **2.0.0** too (D15): plugins built
against 1.x are rebuilt. The runtime protocol stays 1.x. The frozen 1.x
corpora stay on disk, replayed only by builds of their own major; a
`client/2.0.0` and a `plugin/2.0.0` corpus are recorded.

### 6.1.1 History format 5

Format 5 prefixes the stored cron and webhook IDs: `job_id` in
`CheckpointReason::CacheExpiry` and in cache plans, `job_id`/`webhook_id`
in session cron and webhook records, and thread prompts' event origins
(`engine:cron-<id>` and `engine:webhook-<id>` take the prefixed ID, so an
origin's slug may hold `_`), and the `cron:<id>` and `webhook:<id>`
sources of the producer owners the daemon delivers fires and events as. A
`v4_to_v5` converter rewrites them, with format-5 golden trees; `crons.json`,
`webhooks.json`, and thread maps store the prefixed IDs too, each store's
version bumped with the same rewrite at its load (the user's choice of
2026-12-06, D12 and D15).

### 6.1.2 Cleanups in the same bump (D16)

From a scan of the client protocol, every item decided 2026-12-06:

1. **Version gates.** Clients drop every `daemon_*` minor gate in
   `client_state` and their call sites and "daemon too old" branches in
   the web page, the TUI, and the CLI; the transport drops
   `DISPLAY_VIEW_SINCE`, `page_header_for`, and `DaemonTooOld` paths. The
   daemon drops `daemon.restarting` and `DAEMON_STATUS_SINCE`, the
   held-handshake path for pre-1.65 clients, `HISTORY_DELTA_SINCE`, the
   `session_created` downgrade to format 1, and resets the display-block
   minimums (the audience mechanism stays).
2. **Dead onboarding kit.** `onboarding.preview`, its types,
   `OnboardingRunParams.install_kit` and `source`, the result's
   `written`/`skipped`/`written_new`, `ONBOARDING_KIT_UNAVAILABLE`, and
   `OnboardingRequirement::SmallModel` go.
3. **Dead methods and variants.** `run.steer`, `session.children`,
   `SessionRecallInputResult::NotOwner`, and `session.producers` when no
   caller remains.
4. **One name per concept** in client params and client-only results:
   `session` and `runtime` (not `session_id`, `runtime_id`); no bare `id`
   (`cron`, `webhook`, `agent`, `share`, `notification`); `mode`, not
   `delivery`, in `session.submit_input` too. Event payloads keep theirs.
5. **Singular namespaces**: one per noun (`asset.*`, `project.*`,
   `forward.*`, `share.*`, `event.*`, `runtime.*`, `session.*`, `cron.*`,
   `webhook.*`, …). The model catalog's `runtime.snapshot.get` and
   `runtime.changed` become `catalog.get` and `catalog.changed`, so
   `runtime.changed` is the runtimes' (was `runtimes.changed`).
6. **Verbs**: `mcp.server.edit` is `update`, `mcp.server.add` `create`,
   `*.remove`, `machines.forget`, and `session.background.forget` `delete`;
   `session.set_permission_mode` joins `session.permission.*`. `get` names
   a thing's metadata and `read` its content, as `asset.get`/`asset.read`
   do.
7. **Merges**: `session.usage` and `session.tree_usage` are one method with
   `tree`; `share.create`, `session_share.create`, and
   `forward_share.create` are one `share.create` with a target; the
   onboarding `default_model`/`default_model_list` pairs are one list each.
8. **Smaller**: share expiry takes `expires_in_hours` (0 or less: never);
   the hello's unused `features` goes; `ServerHello.machine_id` is
   `machine`.

Left alone: what plugins and stored history share beyond the IDs
(`ProducerDeliveryMode`, event `session_id`s), the deliberate
`Option<Option<T>>` patch fields, the runtime protocol's gates, and
`EventsView::Full`.

### 6.2 Stored data

`crons.json` and `webhooks.json` keep their own stored types (`StoredJob`,
`StoredWebhook`) and their field names: `name`, `delivery`, and `session`
stay on disk and are mapped at the wire boundary, as storage encodings
stay on disk. The IDs are the exception (6.1.1): both stores go to version
2, which stores the prefixed IDs; a daemon reading a version-1 store
prefixes its bare IDs in memory, renames `webhook-events/<id>/` folders to
the prefixed ID, and writes version 2 at the store's next change. Thread
maps live inside the jobs and webhooks they belong to and hold no owner
ID, so they need nothing more. Since 2026-12-24 only version 3 of both files is
read; an older one is refused and left as it is.

### 6.3 Old names in old sessions

A stored log keeps the tool names its model called. Readers that key on a
tool's name for display (the clients' asset cards, subagent rows, goal and
fetch rows) recognise the names before and after phase 1, since frozen
logs must keep rendering. A session that had loaded a deferred tool by an
old name sees it leave at its next round, as a tool whose provider is gone
does, and `tool_search` finds it under the new name.

## 7. Order and verification

1. This spec, pushed alone.
2. Phase 1: engine, coding runtime, clients, regenerated tool reference,
   `AGENTS.md`; the engine, coding runtime, web, and TUI local tiers.
3. Phase 2: permissions, history format 4 and its converter, the
   diagnostics, docs; then the user's own documents, and the agents
   repository once the daemon is installed.
4. Phase 3: client protocol 2.0.0, the stores' wire mapping, TUI, web, CLI,
   baselines, changelog.

Each phase is one commit (or a short series), pushed when its gate passes,
with a local reinstall after; the daemon is never restarted by the agent.

## 8. Open questions

None.

## 9. Decisions

The user decided, 2026-12-06:

- **D1.** Asset tools take `<noun>_<verb>` names; `goal_get`/`goal_set`
  become `goal_read`/`goal_create`, `get_subagent_result`
  `read_subagent_result`, `webfetch` `web_fetch`.
- **D2.** ID parameters are named after the thing (section 4.2), and
  handles carry their kind (`cron_`, `wh_`).
- **D3.** Steer-or-queue is `mode` everywhere.
- **D4.** The list filter says `root`, matching what it means; the shared
  enum is `TargetKind`.
- **D5.** `list_agents` takes `for: "webhook"`.
- **D6.** Display labels are `title`, at most 96 characters everywhere.
- **D7.** Text bodies are `content`.
- **D8.** `share_link` takes `expires_in_hours`; `limit` follows rule 8;
  defaults are declared; webhook arguments are strict; listing tools
  declare no permission.
- **D9.** Permission names follow rules 11 to 15: `web_fetch`, `subagent`,
  `machine` (with `list_runtimes` folded in), `share` kept.
- **D10.** The cron and webhook wire names change with the tools (client
  protocol 2.0.0).
- **D11.** Session logs are migrated to the new permission names (history
  format 4).
- **D12.** Cron and webhook IDs take their `cron_`/`wh_` prefixes everywhere,
  stored history included, with history format 5 (the user's choice of
  2026-12-06 over dropping the prefixes); the client protocol goes to 2.0.0.
- **D13.** `send_message` has no `mode`: every message steers, joining the
  recipient's turn or starting one. `delegate_subagent` has no `resume`:
  follow-up work for a subagent goes through `send_message`, which its
  description says (2026-12-06).
- **D14.** The 2.0.0 bump is also the time to clean up the client protocol
  at large; a scan's findings are decided before phase 3 is built.
- **D15.** The prefixes reach session events too, so the plugin protocol
  also goes to 2.0.0 (chosen over client-only prefixes or none).
- **D16.** Every cleanup of section 6.1.2, the discussion items included.
