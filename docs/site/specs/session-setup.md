# Session settings outside the log, setup resolved live

Status: **implemented** (2026-12-22, in phases 1 to 7 of section 12), for
0.4.0; approved 2026-12-21. The decisions in
[section 2](#2-decisions) are the user's, of 2026-12-21. Section 10 lists
where they meet the code, section 11 the user's answers to the questions it
raised (keep each as simple as possible). History format 9;
client protocol 6.0.0 and plugin protocol 5.0.0; the runtime protocol is
unchanged.

## 1. Problem

Every `run_started` copies the agent's whole setup into the log: `agent` (an
`AgentSnapshot`: the composed prompt, permissions, delegation policy, the
fallback list with full model bindings) and `internal_agents` (three
definitions, each with its prompt and fallbacks). `session_created` and
`delegation_reserved` copy it once more.

**What the user's sessions show** (week to 2026-12-21): 12,608 run starts,
each about 13 KB, plus about three fallback lists of about 6.6 KB that the
writer moves to `blobs/` files (`crates/engine_store/src/events/blobs.rs`,
`VALUE_BLOB_MIN_BYTES`). Only 250 of those lists were distinct.

**What it costs** (`release-scan-2026-12-21/perf-store.md`, beside the
repository, "Run starts: where the time goes"): a record that names a blob
makes the append an ownership transaction (blob file and its folders, the
cleanup queue, the redo intent, the log, the owner journal), 4 to 9 syncs,
all under the session's lock. A first run start took 160 to 185 ms, a later
one 38 to 145 ms on a busy disk, and every other write to the session waited.

The copies buy little. Nothing replays a past run's permissions or fallback
list, and a session's own choices (its model, its permission mode, its
rules) are spread over log events that a revert rolls back with the
conversation.

## 2. Decisions

The user's, 2026-12-21:

1. **A session's own settings live outside the log**, in a file per
   session, written only when they change: its model pick, permission mode,
   grants and session rules. A revert never touches them. The log events
   that hold them today (`session_model_selected`, `permission_mode_set`,
   and the rest in section 5.4) are no longer written.
2. **Shared setup is not copied into sessions:** the agent's definition,
   configuration defaults (`default_model` and the like), the provider
   catalog, `AGENTS.md`, skills, MCP, plugins. A session names its agent;
   the setup is resolved in memory when needed, and an edit applies at the
   next run. Nothing is compared or written per run.
3. **`run_started` records only the run's selection,** not the agent or its
   fallbacks. `session_created` and `delegation_reserved` drop their
   snapshots too, where they exist only to freeze setup.
4. **A revert rolls back only the transcript.** The session's model becomes
   the last kept run's model M. Its fallbacks: M first, then the agent's
   current list in its order, the models before M included (a pick moves to
   the front, [delegate-model-effort](delegate-model-effort.md) section 4.4),
   so M ahead of the whole list when the list does not name it; when M is
   unavailable, the list as it is, with a notice. A run that settled on a
   fallback still starts its next run there and leaves out the models
   before it (`SessionModelState::continuation`). (Corrected 2026-12-21:
   the first wording said "M and the entries after it", which described
   today's rule wrongly.)
5. **The composed prompt stays stable** for provider caching: it is composed
   again only at the refresh points of
   [frozen context](frozen-context.md#6-a-frozen-context-for-every-model).
   When a revert cuts it, the next run may compose again; one cache miss is
   acceptable. This spec decides where it is kept (section 5.2).
6. **A run in progress keeps its setup in memory.** A run started after a
   daemon restart uses the current setup.
7. **A fork copies the session's settings** as they are when it forks.
8. **A deleted agent** (a rename counts as a delete) stops the session as
   section 7 describes. Nothing switches to another agent on its own.
9. **New history format.** Old logs keep opening; opening one derives the
   settings file from its events. Frozen corpora and golden logs are never
   regenerated; the new format gets golden trees of its own.

## 3. In brief

- `settings.json` in each session's folder holds what the session chose
  (section 4). The engine keeps it in memory with the session, writes it
  with a synced replace when it changes, and sends it to clients in
  `SessionMeta`.
- `run_started` is a few hundred bytes: `client_run_id`, `selection`,
  `input_through_seq`. It names no blob, so a run start is one append and
  one log sync.
- The composed prompt is a log record, `system_prompt_composed`, written
  when a run composes it (a refresh point) and in force until the next one
  (section 5.2).
- The engine resolves the agent, its fallback list, and the internal agents
  from the live registry at run admission, as it already does, and keeps
  the result in memory for the run. Between runs, whatever needs a run's
  setup (titles, manual compaction, the agent-switch handoff, memory
  access, the permissions API) resolves it the same way.

## 4. The session settings file

### 4.1 Contents

`<session-dir>/settings.json`, beside `events.jsonl`, for every root and
child session (`subagents/<id>/settings.json`). The reviewer's hidden log
has none.

```json
{
  "version": 1,
  "revision": 7,
  "model": {
    "selection": {"agent": "build", "preset": null,
                  "model": {"model": "anthropic/claude-opus-5-5", "variant": "high"},
                  "acp_runtime": null},
    "choice": {"model": "small_model", "effort": 75},
    "settled_fallback": false
  },
  "permission_overlay": {"rules": [], "reviewer_rules": [], "suggestions": []},
  "tool_exposure": {},
  "permission_mode": "ask",
  "tree_grants": []
}
```

- **`model`:** the session's selection and whether it settled on a fallback
  (today's `SessionModelState.selection` and `successful_fallback`). Absent
  until something is picked or a run moves it; the session then runs on
  `session_created.creation_selection`.
- **`model.choice`:** the model and effort the session was asked to run on,
  as written, in the shape of a job's model (`JobModel`: `model`, a model key
  or a field such as `small_model`, and `effort`, each optional): a cron or
  webhook template's, or `delegate_subagent`'s `model` and `effort`. Absent
  for a plain pick. Admission resolves it against the agent's current list
  at every run with `native_chain` and `apply_effort`, as the fire or the
  call did, so a field's models stay in front and every fallback keeps the
  level the effort gives it. A pick from a client replaces the selection and
  removes the choice. (Added 2026-12-21: the snapshot's chain carried both,
  which the first draft missed.)
- **`permission_overlay`:** the session's rules, reviewer rules, and
  approval suggestions (today `session_permission_overlay_set` and
  `session_permission_suggestions_set`).
- **`tool_exposure`:** the session's tool group and skill choices (today
  `session_tool_exposure_set`; see section 11).
- **`permission_mode`** and **`tree_grants`:** root only, since both are the
  tree's. A grant is today's `TreeApprovalGrant`, whole. The grant
  invalidation journal (`grant-invalidations.jsonl`) stays as it is and
  still applies over these grants.
- **`revision`** counts writes. **`overlay_revision`** is the revision of
  the latest write that changed the overlay's rules or reviewer rules
  (suggestions change no rule). It replaces the overlay epoch that
  approvals compare (`permission_overlay_epoch`, the seq of the latest
  overlay event): a pending approval is checked again, and an "approve for
  the tree" or session-rule answer refused as changed, only when it moved,
  never because the model or the tool exposure changed. (Added 2026-12-22.)

The protocol type is `SessionSettings`; unknown members are refused on
write and kept on read, like every stored record (a newer build's file
opens in an older 0.4 build without losing what it added).

### 4.2 Writing it

- **Who.** Only the process holding the tree's ownership lock
  ([tree ownership](tree-ownership-lock.md)) writes, under the session's
  mutation lock, the one log appends take. A write that fails leaves the
  file and the in-memory copy as they were and fails the request.
- **How.** The store's staged-rename replace, as `metadata` and
  `view.json` are written, but synced: write `.settings.json.<unique>.tmp`,
  sync it, rename it over, sync the folder. Then the in-memory copy changes
  and `SessionMeta` is published.
- **When.**
  - a client picks a model or agent (`session.select_model`, a submit whose
    selection differs), or an ACP runtime detach drops `acp_runtime`;
  - the permissions API, the tool exposure API, the approval reviewer's
    saved rule, an "approve for the tree" decision, a permission mode
    change;
  - a run whose model moved: it settled on a fallback (its first successful
    turn on a later entry), or its model was unavailable and it ran on the
    list's head (decision 4's notice). This is the one engine write, and
    rare; without it every later run would try the dead model first again.
    The store makes it as it appends the run's `run_started` (a selection
    other than the session's: the head, or a template's) or the turn that
    settled (`model_turn_committed` on a later entry of the chain the log's
    model fold holds), so it is in the file before either publishes;
  - a revert or a fork through an earlier point (section 4.4);
  - session creation, when it has anything to record.
- Run admission never writes it otherwise.

### 4.3 Reading it, and other processes

The tree's load reads every member's file with the logs and keeps it with
the session's projection. A process that opens a tree it does not own
(another `cookie` on the same data root) reads the file the same way and
never writes it. A missing file means an empty one, unless the log is of
format 8 or older (section 4.6). Unlike `metadata` and `view.json`, it is
not a cache: a file that does not parse fails the session's load, as a
damaged log record would, and is never rebuilt from the log.

### 4.4 Revert and fork

- **A revert** cuts the log and then writes `model`, nothing else: the
  selection of the last kept `run_started`, its model being M of decision 4
  (the run's `selection.model`, or the target of its last `model_fallback`
  when a turn on that target then committed successfully, which also sets
  `settled_fallback`). With no run kept, `model` is removed and the session
  runs on its creation selection. The agent follows the model: a revert past
  an agent switch puts the session back on the agent of the kept run. A
  crash between the cut and the write leaves the old model, which the user
  can pick again.
- **Rules, mode, exposure, and grants stay** (section 11).
- **A fork** copies the file as it is (decision 7), rewriting each grant's
  `root_session_id` when it starts a new tree, then applies the revert rule
  for `model` when it forks through an earlier point than the tip.

### 4.5 Archive, delete, shares, moves

The file is inside the session's folder, so archiving (the tree's
`.archive.tar.zst`), unarchiving, deleting a tree or a child, and filing a
child into its tree carry or remove it with the folder. Nothing else needs
changing. A conversation share copies the log only: a guest's `SessionMeta`
leaves `settings` out. There is no session transfer between machines; a
tree that changes owning process is read afresh at its load.

### 4.6 Logs of format 8 and older

No log is rewritten. A build of format 9 stamps `sessions/layout.json` with
history format 9 at its start, so a format-8 build refuses the store, and
leaves each log as it is until it is first opened for writing:

- **A write-capable open** (the tree's owner adopting or reopening the
  session) of a log of format 7 or 8 folds its setting events, as the folds
  always did, writes `settings.json` from them, and then appends
  `history_format_raised { history_format: 9 }`. A crash in between derives
  the file again at the next open. The log reads as format 9 from that
  record on: its effective format is its `session_created`'s, raised by
  that record, which the log's state folds, and the validator and every
  reader keyed on the format use it. The open also refreshes the session's
  `metadata` cache and announces it, so its listing carries the settings.
- **`tree_grants`** of a root are the tree's `tree_approval_grant_committed`
  records, whichever member's log holds them (an approval for the tree is
  recorded where it was asked), as the tree's load gathered them. A tree's
  load also reads the root's file, so the grants are the union of both,
  each once.
- **A read-only open** derives the settings in memory and writes nothing.
- **A revert or a fork** whose cut falls before the record appends it again
  after the cut, with the settings the session already has.
- **A log of format 6 or older** is refused and left as it is (since
  2026-12-24; [compatibility v1](compatibility-v1.md) section 8.7).
- **A session not opened since the upgrade** lists with what its `metadata`
  cache held, without `settings`, until it is opened for writing.

The raised logs keep their old setting events and snapshots; nothing reads
them again.

## 5. The log in format 9

### 5.1 `run_started`

```json
{"type": "run_started", "client_run_id": "...", "selection": {...},
 "input_through_seq": 41}
```

`selection` stays a whole `RunSelection` (agent, preset, model and variant,
ACP runtime), not only the model: the agent names who made the run's turns
(attribution, the handoff rule of
[agent switch](agent-switch-handoff.md#4-when-a-switch-hands-off)), and the
agent and preset decide whether the next run is a refresh point.
`revisions` is not written: it named the revisions the copied bindings came
from.

### 5.2 The composed prompt

**It stays in the log,** as `system_prompt_composed { composed_prompt,
prompt_fingerprint, blocks }`, now written in two places: at a run's
admission when the run composes its prompt (a refresh point, section 6.1 of
frozen context: the session's first run, a change of agent or preset, an
eager tool change), and at a checkpoint inside a run, as today. A run that
does not compose writes nothing.

**The prompt in force** is the latest such record in the log, or, in a log
converted from format 8 or older, the latest `run_started.agent` if that is
later. A run's requests carry it; the store's validator, the prompt-block
fold, `run_agent_prompt`, and the clients' system-prompt row all read it.
The store's state keeps the sequence of that record (from phase 4), so
finding it is one read of one record, never a pass back through the log,
and the display view's header keeps the latest such record whether or not
a `run_started` follows it.

**Why the log, not the settings file:** the prompt belongs to the
transcript. The turns after it were made with it, and their reasoning is
bound to it (the prefix fingerprints of frozen context, section 4). A
revert cuts it together with the tool round and the `AGENTS.md` and memory
turns composed with it, so the kept context stays consistent. After a revert
that cut the latest record, the prompt in force is the earlier record the
kept turns were made with, which keeps their cache; only a revert to before
the first run leaves none, and the next run composes. In the settings file
it would outlive a revert and no longer match the kept turns.

`prompt_blocks_recorded` is no longer written: `system_prompt_composed`
carries its blocks. A plugin that replaced the prompt records no blocks, as
today.

### 5.3 `session_created` and `delegation_reserved`

- **`session_created`** drops `creation_agent` and keeps
  `creation_selection`. Two facts of a delegated session were frozen in
  that snapshot and are not shared setup, so they become their own
  members:
  - `delegation_ceiling` (optional integer): the depth ceiling the child
    was created under (today `creation_agent.delegation
    .effective_depth_ceiling`); absent for a root, and for a child whose
    agent did not delegate, which then uses `[runtime.delegation]
    max_depth` as today;
  - `inherited_models` (list, empty by default): the parent's models that
    a child whose agent names none inherited at delegation (today that
    child's `creation_agent.fallback_chain`).
- **`delegation_reserved`** drops `child_agent` and `revisions`, and gains
  `selection` (the child's run selection) and `inherited_models`.
  `cache_strategies` then has one entry per inherited model (empty when
  the child has its own list), and `request_fingerprint` hashes the request,
  the selection, the inherited models, and those strategies. A reservation
  written before format 9 keeps its stored fingerprint: the reader trusts
  it and never recomputes, and a retried call that meets it is matched by
  invocation and request only.

### 5.4 Events no longer written

`session_model_selected`, `permission_mode_set`,
`session_permission_overlay_set`, `session_permission_suggestions_set`,
`session_tool_exposure_set`, and `tree_approval_grant_committed`. Their
types stay in the schema for older logs. The approval rows already say when
a decision approved for the tree.

### 5.5 What the store's validator checks

The loader's cross-event checks (`RunAttribution` in
`crates/engine_store/src/events.rs`) lose the frozen chain, so for a
format-9 run they check:

- the first attempt (`fallback_index` 0) resolves to `selection.model`
  (attempts on a skill's model override keep today's treatment);
- a `model_fallback` moves from the active index to the next, from the
  model of the active attempt, to a model other than every one the run
  already left;
- each later attempt resolves to the latest fallback's `to`;
- each attempt's `prompt_fingerprint` is the prompt in force's.

The check that internal-agent usage names the run's frozen internal agent
goes. Runs of older logs are checked as today. The checks are weaker than
before (an attempt's model is no longer checked against a list), which is
the price of not writing the list.

### 5.6 Blobs and artifact ownership

A format-9 `run_started` names no blob, so it adds no owner record, and an
ordinary run start is a plain append ([artifact
ownership](artifact-ownership.md#what-the-store-writes): "events without
artifact references do not add an ownership record"). `blobs.rs` stops
moving `run_started` members out; it still reads them back in older logs,
whose owner records stay and are dropped by a revert as today. Nothing is
migrated. `settings.json` and `system_prompt_composed` hold no artifact
references.

## 6. Resolving the setup

### 6.1 At run admission

Admission already resolves the agent and model from the live registry
(`freeze_root_selection`, `freeze_delegated_selection`). It keeps doing so
and keeps the `FrozenRunPolicy` in memory for the run (decision 6), with
two changes:

- **The fallback list is always decision 4's rule** over the agent's
  current list, starting at the session's model (or the request's): that
  model first, then the list's other models in their order
  (`cookie_agent_protocol::model_first`, so the TUI's model picker for a
  delegated session uses it too), each at the level `model.choice` gives
  it. The pinned chain (`pinned_chain`, from `SessionModelState::chain()`),
  which kept a session on the list its latest run froze, goes: an edited
  list applies at the next run. `SessionModelState::continuation` keeps its
  rule, fed by that list.
- **`model.choice`** is written when a cron or webhook fire creates its
  session (`JobChoice.model`, the template's) and when `delegate_subagent`
  creates a native child (its call's `model` and `effort`), and resolved at
  every admission with `Engine::choice_chain`, the one function the fire
  uses too. A delegated agent that inherits its parent's models took the
  choice's chain as those at creation, so only an agent with models of its
  own resolves it again. Phases 1 to 3 kept the creation chain for a first
  run and the latest run's levels for a later one (`policy::Kept`); a
  session of format 8 or older has no choice to derive, so its later runs
  take each model's default level. (Added 2026-12-22.)
- **A delegated session** takes its ceiling and inherited models from its
  `session_created` (section 5.3), its agent from its settings, and no
  longer falls back to the default root agent when its agent is gone
  (section 7).
- **A root session whose agent is gone** is not repaired to the default
  agent either (`best_effort_root_selection` fails with
  `EngineError::AgentMissing`); an agent that exists but has no model it
  can run still is, and so is a selection whose preset is gone.

A retried `session.submit_input` for a run that already started answers
with that run's `selection` instead of recomputing a continuation from the
run's frozen chain.

### 6.2 Between runs

Code that needs a run's setup when the run is not live resolves it from
the run's `selection` against the current registry: the agent of the
selection, its current permissions and internal agents, and as active model
the resolved model of the run's last attempt. That replaces
`latest_run_policy` and `historical_title_policy` (titles, `session.compact`,
the handoff's outgoing run). When the run is live, its in-memory policy is
used, as today. When the model is gone, the session's current model is used;
when the agent is gone, section 7 applies.

This is `Engine::resolved_run_policy`: it freezes the selection through
admission's own `freeze_root_selection` and `freeze_delegated_selection`, and
its first model is the one it resolved. `Engine::governing_agent` takes the
live run's policy, else lays the session's agent's current rules and tool
exposure over the latest stored snapshot, or, in a log of format 9, which
stores none, over the agent as the registry resolves it now, with no agent
rules when the agent is gone. A past run whose agent is gone is not
repaired to another agent: `resolved_run_policy` fails with
`EngineError::AgentMissing`, so a session whose agent is gone gets no
automatic title and `session.compact` is refused, while the handoff's
outgoing run gives way to the incoming one, as for an ACP agent. The history views
(`sessions/history.rs`: `session.history`, and the context a delegated child
inherits) assemble a run of format 8 and older with the binding it recorded
for its last attempt, so such a log reads as recorded whatever the registry
has now. A format-9 run records no binding: its last attempt's model is
bound against the current registry, or the session's current model when
that one is gone, whether or not its agent still exists.

**Finding a run's records without reading the whole log.** A run's
selection and, in format 8, its snapshot come from the projection's runs
(`RunProjection`). From phase 4 the projection also keeps each run's start
sequence, its last attempt (resolved model and fallback index), and the
sequence of the prompt in force when it started or last composed, so the
last model and the binding of a run are read from the fold, and its prompt
from one record at a known sequence. Only a run the projection no longer
holds (one older than the ended runs an ACP agent's window keeps) takes a
pass over the log; the latest run's pass starts at its own `run_started`
(`EventLog::history_for_run`), an older run's at creation.

## 7. A deleted agent

An agent is **deleted** for a session when the session's agent is not in
the registry for its preset, or is disabled or of a mode it cannot run in.
A rename is a delete. A missing preset is handled as today.

**Root session.**

- A run in progress finishes on its in-memory setup.
- The next input waits: it is queued as a held session's input is
  ([restart recovery](restart-recovery.md#5-the-queue-box)), producer
  messages wait the same way, and no run starts.
- `SessionMeta.held` reports a new open-enum value, `agent_missing { agent
  }`, derived on load and on registry changes, not recorded in the log.
  The TUI and web banner says the agent no longer exists and opens the
  existing agent picker; Enter in an empty TUI composer opens it too, and
  the web composer offers Send, not Resume. Picking one is an agent switch (with its handoff);
  the queued input then runs.
- An agent of the same name coming back clears it: at the next registry
  change for the sessions this process has loaded, at load for the rest,
  and the queued input runs.
- A pick is a user action: it clears `agent_missing` and runs the queue at
  once, carried entries included: when a restart carried input over, the
  pick resumes the restart's hold as Resume does, and the one run that
  starts takes it all. The agent coming back is not a user
  action: it only clears `agent_missing`, and whatever hold remains then
  applies as it does today. A carried queue waits for its Resume, and a
  queue that was not carried runs. An input queued while the agent was gone
  runs on the session's current selection when its own agent is still
  gone, and as queued when that agent came back; a wake of the session
  (a producer's message, a goal) follows the same rule.
- `agent_missing` shows over a recorded hold, and the recorded hold shows
  again once it clears. Plugin and runtime producers are refused with the
  held refusal, its reason `agent_missing`, and agent mail is refused.
- A run cut off by a restart ends `interrupted` with the restart notice, as
  today; its inputs stay queued and the session shows `agent_missing`.

**Subagent session.**

- `send_message` to it, and a `delegate_subagent` that resumes it, are
  refused: *`<handle>`'s agent `<agent>` was deleted, so it cannot take
  messages. Read what it did with `read_subagent_result`, and delegate a
  new subagent to go on.*
- A run a restart cut off ends `failed` with that reason instead of
  `interrupted`, and is reported to its parent as failed.
- It shows `agent_missing` as a root does, and the user's input to it waits
  in its queue until its agent comes back, which runs it. No pick switches
  its agent: a subagent runs only the agent it was created with, so
  delegated admission fails with `EngineError::AgentMissing` and a pick
  of another agent is refused. The banner says the agent was deleted and
  points to `read_subagent_result` and a new delegation, with no picker.
- Nothing switches it to its parent's agent or the default agent.
- Its agent is gone when it is not in the registry for its creation preset
  (the shared agents when that preset is gone), or is disabled or
  `internal`.

**Crons and webhooks** queue nothing. A fire or event that targets a
session whose agent is deleted, or that would create a session with a
deleted agent, is recorded as `Failed { error }` in the item's history
(`CronFireOutcome`, `WebhookEventOutcome`) and counts toward
`max_consecutive_failures`. A cron fire into a session that also has a
recorded hold is skipped for that hold first, as today.

## 8. Readers of the frozen setup

Every non-test reader of the snapshot, and what it uses instead. Files that
only use `run_started` as a run boundary, or read `selection` or the
in-memory policy, are unchanged: `input_lanes.rs`, `display_view.rs`
(except below), `goal_projection.rs`, `events/model_context.rs`,
`recovery.rs`, `delegation/ended.rs`,
`messaging/mailbox.rs`, `push_signals.rs`, `acp/compaction.rs`,
`acp/runner.rs`, `model_history.rs`, `model_history/acp.rs`, `skills.rs`,
`tool_execution.rs:2068,2881`, `loop_guard.rs`, `client_state/outbox.rs`,
the TUI's `refresh.rs` and `sessions.rs`.

| Where | Reads today | Instead |
|---|---|---|
| `protocol/src/session_model.rs` | `SessionModelState` folds selection, settled fallback, and the chain from `run_started.agent` | `settings.model`; the fold stays to derive settings from old logs, and until phase 5 also tells the store when a run settled on a fallback (4.2) |
| `engine_store/src/events/state.rs`, `state/reference.rs` | model fold, overlay epoch, grants fold | settings (`overlay_revision` is the epoch); `STATE_VERSION` raised |
| `engine_store/src/events.rs` `PromptBlockFold` | `run_started.agent.composed_prompt` | the prompt in force (5.2) |
| `engine_store/src/events.rs` validator | agent, internal agents, prompt fingerprint, selected suffix | 5.5 |
| `engine_store/src/events/blobs.rs` | moves out `agent.fallback_chain` and internal `fallbacks` | reads old logs only (5.6) |
| `engine_store/src/session/fold.rs`, `mod.rs` | `RunProjection.agent`, `SessionProjection.creation_agent` | removed; the projection gains `settings` |
| `engine_store/src/session/reviewer.rs` | writes `creation_agent` on the reviewer log | not written |
| `engine_store/src/delegation_events.rs` | `child_agent`, suffix-matched cache strategies, fingerprint over the snapshot | 5.3 |
| `protocol/src/display_view.rs` | keeps the latest `run_started` in a window's header | also the prompt in force |
| `engine_permissions` `governing_agent` | the latest run's snapshot, else the creation snapshot | the live run's policy, else the session's agent resolved now; a deleted agent gives no agent rules (listing only) |
| `engine/src/runtime/model_loop.rs` | `pinned_chain`, `creation_agent` (id, ceiling, inherited chain), a retry's frozen chain; writes the snapshot | 6.1; writes 5.1 and 5.2 |
| `runtime/frozen_context.rs`, `runtime/helpers.rs` | the latest run's prompt, agent, preset | the prompt in force and its run's `selection` |
| `runtime/restart_recovery.rs` `record_restart_hold` | the ended run's `agent`, to tell an ACP run | `selection.agent` |
| `runtime/titles.rs` (with `compaction.rs`, `acp/handoff.rs`) | `latest_run_policy` from `run_started` | 6.2 |
| `runtime/compaction.rs` `active_compaction_binding` | the frozen suffix at the active index | the run's last attempt's model, resolved now |
| `runtime/memory/runs.rs` | the latest run's snapshot for memory access | the live run's policy, else 6.2 |
| `runtime/internal_agents.rs`, `approval/flow.rs` | the run policy's frozen internal agents | unchanged in memory; resolved now between runs |
| `runtime/submit.rs`, `artifacts/delivery.rs`, `delegation/model_choice.rs` | `creation_agent`, the pinned chain | settings and the 6.1 rule |
| `tool_execution.rs:713`, `messaging/api.rs`, `cron_tools.rs`, `background_tasks.rs`, `acp/wakes.rs`, `delegation.rs:4294` | `creation_agent.agent` as the session's agent type | `meta.creation_selection.agent` (the same value) |
| `sessions.rs`, `admission.rs`, `acp/subagents.rs` | write the creation snapshot and setting events | 5.3; settings writes |
| `approval/projection.rs`, `permission_api.rs`, `exposure_api.rs`, `attachments.rs`, `sessions.rs` (mode) | append setting events | settings writes (4.2) |
| `client_state/src/reduce.rs`, `lib.rs`, `history.rs` | `run_snapshot`, `run_agent`, `creation_agent`, model and exposure folds, the grant row | `run_agent` from `selection.agent`; a `system_prompt` fold of the prompt in force; model and exposure from `SessionMeta.settings`; no grant row |
| `client_state/src/rows.rs` | `system_prompt_source` from the snapshots | the prompt in force; no row before the first run |
| `client_state/src/model_draft.rs`, `web/src/workspace.rs` | follow `session_model_selected` | follow `SessionMeta.settings.model` |
| `tui/src/ui/app/agents.rs` `persisted_chain`, `tui/src/ui/transcript/mod.rs` | the snapshot's suffix; the snapshot's prompt | the 6.1 rule over the agent's listed models, or `inherited_models`; the prompt in force |

## 9. Protocols and compatibility

**Why a major.** In client protocol 5.x `run_started.agent` and
`internal_agents`, `session_created.creation_agent`, and
`delegation_reserved.child_agent` are required members of information
types. Making them optional or removing them is major
([compatibility](../reference/compatibility.md), the checker's table). Old
clients also learn the session's model from `session_model_selected`,
which stops; that is a change of meaning. So client protocol 6.0.0 and
plugin protocol 5.0.0 (session events belong to both). The runtime protocol
carries no session events and stays.

**Why not have the daemon fill `agent` for older clients:** it would make
up a snapshot the run never had, pay the per-run resolution this removes,
and still leave older clients without the session's model. A major costs
little: the daemon serves one major, and the TUI and web page ship with it.

**6.0.0 changes:**

- `run_started.agent` and `internal_agents` become optional, written only
  by format 8 and older; `revisions` is no longer written.
- `session_created.creation_agent` becomes optional (format 8 and older);
  `delegation_ceiling` and `inherited_models` are added.
- `delegation_reserved.child_agent` becomes optional (format 8 and older);
  `selection` and `inherited_models` are added.
- `system_prompt_composed` is in force until the next one, and is also
  written at a run's admission.
- `SessionMeta.settings`: `model`, `tool_exposure`, and, for a root,
  `permission_mode` (the permissions API and approvals keep serving rules
  and grants). It is published with every settings write.
- `HeldReason` gains `agent_missing { agent }`.
- The events of section 5.4 are documented as format 8 and older.

**6.1.0 (plugin 5.1.0)** adds `history_format_raised { history_format }`,
the record that raises a log of format 8 or older to format 9 without
rewriting it (section 4.6). It is a minor: the 6.0.0 corpus is frozen, and
readers skip an event type they do not know. `SessionSettings`, the
`settings.json` record, is in the protocol crate but on no wire.

The two items queued for the next major in
[compatibility v1, section 3.4](compatibility-v1.md#34-queued-for-the-next-major)
may ride along; they are not part of this spec.

**What clients show for a new run:** the agent from `selection.agent`, the
model from `selection.model` and the attempts' resolved models, and the
system prompt row from the prompt in force, with its blocks. Nothing a view
shows today is lost; a past run's permission list and fallback chain were
not shown anywhere but the delegated model picker, which now shows the
current list.

**History format 9.** A format-8 build cannot read the settings file, so it
must not open a format-9 store: `sessions/layout.json`, stamped 9, stops it.
Format 9 stores its records as format 8 does, so there is no record
converter `v8_to_v9`: a log reaches format 9 by `history_format_raised`
(section 4.6), and the converters of older formats stop at 8
(`CONVERTED_HISTORY_FORMAT`). Format-9 readers read every older record as
before.

## 10. Conflicts

- **The history format is 9, not 7.** `HISTORY_FORMAT` is already 8
  ([lean session logs](lean-session-log.md)).
- **Decision 3 keeps more than model and variant.** `run_started` needs the
  whole `RunSelection` (5.1): the agent for attribution and the handoff
  rule, the agent and preset for refresh points. It is about 200 bytes.
- **Decision 1's "only when a client changes them" has one engine write:**
  a run that settles on a fallback, or replaces an unavailable model, writes
  the session's model (4.2). Without it every later run would try the dead
  or failing model first again, which today's fold avoids.
- **Decision 3 for `session_created` and `delegation_reserved`:** their
  snapshots also froze two facts that are not shared setup, a child's depth
  ceiling and the models it inherited. They stay, as two small members
  (5.3).
- **Decision 5's "next run composes again":** with the prompt in the log,
  a revert that cuts the latest prompt leaves the earlier one the kept
  turns were made with, and the next run uses it, as it does today. It
  composes only when no prompt is left. This keeps the cache where the user
  accepted a miss.
- **Decision 4 and the agent:** the revert rule sets the whole selection,
  agent included, to the last kept run's. A model from one agent's list
  under another agent would not make sense.
- **The validator gets weaker** (5.5): attempts and fallbacks can no longer
  be checked against a list the log no longer holds.

## 11. Questions the user answered

1. **Grants given in reverted turns stay,** tree grants and session rules
   alike (decision 1). Today a revert removes them with the events.
2. **Tool exposure** is a session choice like its rules, so it moves to the
   file. The project, the attachments, and the title stay in the
   log: they are announced to the model, and a revert should keep the
   announcements and the state together.
3. **A fork through an earlier point** copies the settings and then applies
   the revert rule to the model (4.4).

## 12. Phases

Each phase is one commit, gated with its focused tests and pushed on its
own.

1. **The fallback rule.** Decision 4's rule as one protocol function;
   admission uses it for root and delegated runs instead of the pinned
   chain; a retried submit answers with the run's selection. Still writes
   the snapshots.
2. **Readers off the snapshot.** Section 6.2's resolution (titles,
   `session.compact`, the handoff, memory access, `governing_agent`,
   `active_compaction_binding`); the prompt in force read from
   `system_prompt_composed` or `run_started.agent`; identity readers on
   `creation_selection.agent`. No format or wire change.
3. **Client protocol 6.0.0 and plugin protocol 5.0.0.** The optional
   members and additions of section 9, with `SessionMeta.settings` filled
   from today's folds; the clients switch to it, to `selection.agent`, and
   to the prompt in force; the TUI picker uses phase 1's function. The
   daemon still writes everything. Baselines, protocol changelog, and the
   `client/6.0.0` corpus. Landed as two commits: 3a, the wire major and the
   daemon (`SessionMeta.settings` worked out from the folds whenever they
   change and never stored in the state file, so `STATE_VERSION` stays;
   run selections and snapshots read from the projection's runs), and 3b,
   the clients, with no wire change. A session not written since the
   upgrade lists with empty `settings` until its next write, so in phase 3
   the clients keep the model draft and tool exposure on the event folds,
   which the daemon still writes; 3b moves the system prompt row, run
   attribution, and the delegated picker.
4. **The settings file and format 9.** `SessionSettings` in the store
   (read, synced replace, fork copy, revert's model write, derivation on
   conversion and read-only open); the engine writes it instead of the
   events of 5.4; admission resolves `model.choice` in place of
   `policy::Kept`; approvals read grants and the epoch from it; `v8_to_v9`;
   `STATE_VERSION` raised. Under the same bump, `RunProjection` gains the
   run's start sequence and last attempt, the state keeps the sequence of
   the prompt in force (5.2), and the display header keeps the latest
   `system_prompt_composed`; every session is folded once more after the
   upgrade. A new root's file records the permission mode it was created
   with (the configured default when its creator picks none); a format-8
   tree that recorded no mode reads as `auto_approve`, as it always has.
   Conversion also refreshes each session's `metadata` cache, so every
   `SessionMeta` carries its settings. The clients' model draft and tool
   exposure then read `SessionMeta.settings` alone, without the event
   folds they fall back to in phase 3, and the draft's pick detection moves
   with them: this client's pick is confirmed once the settings hold it (or
   by a `session.select_model` result that changed nothing, when no upsert
   follows), another client's arrives as a `sessions.changed` upsert, since
   no `session_model_selected` is written. Landed as five commits: 4a, 4b in
   three, and 4c, the clients. In 4c each client hands every
   `SessionMeta` it lists, reads in a tree, or receives in an upsert to its
   store (`StateStore::note_session_meta`), and a session's projection,
   even one a replay or an older page builds anew, shows those settings.
   An upsert that moves the viewed session's model counts as another
   client's pick unless it holds the selection this client last sent, a
   fallback a run settled on, or a job's choice a run kept; a run that
   starts on another selection than the settings' with no choice (its
   model was gone) reads as one too.
5. **The lean records.** `run_started` of 5.1, `system_prompt_composed` at
   refresh points, `session_created` and `delegation_reserved` of 5.3, the
   validator of 5.5, `blobs.rs` writing no `run_started` blobs. Landed as
   two commits: 5a, the run records (`run_started`, `system_prompt_composed`
   at a composing run's admission, the validator, the blobs), and 5b,
   `session_created` and `delegation_reserved`. A composing run whose prompt
   and blocks equal the `system_prompt_composed` in force writes nothing.
   Admission decides what the run records, and the run writes it before its
   first request, where `prompt_blocks_recorded` was written (a producer's
   run is admitted on the session actor, which an append from admission
   would wait for). A refresh point compares the run with the run whose
   prompt is in force, so a run stopped before it wrote its own changes
   nothing. The log's state keeps the record of the prompt in force whole,
   and the selection of the run it belongs to, so a run reads both with no
   pass and no lookup of a run the projection may have let go. In 5b a
   child's ceiling and inherited models are read from its `session_created`,
   which the log keeps in memory, so the projection keeps `creation_agent`
   only for older logs and `STATE_VERSION` stays; an ACP agent's subagent
   session copies both from its parent's. `governing_agent`'s base, for a
   session that froze no agent, is its agent built from the registry now
   (the default agent when it is gone, whose rules are then dropped). A
   format-9 reservation holds the child's selection and inherited models,
   and a retry that meets an older one matches by invocation and request.
6. **A deleted agent.** Section 7: `agent_missing`, the queued input, the
   banner and picker in both clients, the subagent refusals, the restart
   outcomes, the cron and webhook failures.
7. **Golden format-9 tree and documents.** Record
   `crates/engine/tests/fixtures/history/9/` with its own recorder run;
   update the documents of section 14 and the changelog. The golden tests
   that read the newest format read format 9's trees, but one: the check
   that the reviewer's logs hold what its render gives stays on format 8,
   whose runs froze the approval agent its bounds come from. A format-9 run
   records none, and the live one would tie a frozen tree to the build's
   approval prompt.

## 13. Tests

1. **Fallback rule** (phase 1): M in the list gives M and what follows; M
   not in the list gives M ahead of the list; M unavailable gives the list
   and a notice. An edited list reaches the next run of an existing session.
   A retried submit returns the run's selection.
2. **Readers** (phase 2): a title and a `session.compact` after the run
   ended, and after a restart, use the agent's current setup and the run's
   last model; `governing_agent` between runs reflects an edited agent's
   permissions.
3. **Clients** (phase 3): the system prompt row, run attribution, the model
   draft, and the delegated picker come from `SessionMeta.settings` and the
   prompt in force; a format-8 log still shows them. `scripts/test-web-page.sh`
   for the scenarios that pick models or agents.
4. **Settings file** (phase 4):
   - a model pick, a rule, a mode change, a tree approval, and an exposure
     change each write the file once, and a reopen reads them back;
   - a revert keeps rules, mode, exposure, and grants, and sets the model
     (and agent) to the last kept run's, including a settled fallback;
   - a fork copies the file, with its grants on the new root;
   - converting a format-8 tree writes files equal to the folds of its
     logs; a crash between the file and the stamp converts again; a
     read-only open writes nothing;
   - a second process that does not own the tree reads the file and refuses
     to change settings;
   - archive and unarchive keep the file; a corrupt file fails the load.
5. **Lean records** (phase 5):
   - a run start appends one record with no blob and makes one log sync and
     no owner journal write (the store's sync counter);
   - the second run of a session writes no `system_prompt_composed`; the
     first run, and an agent switch or an eager tool change that changes the
     prompt or its blocks, each write one (a composed prompt equal to the one
     in force writes nothing);
   - the selection of the run whose prompt is in force outlives any number
     of later runs that wrote none, so a refresh point still compares with
     it once the projection has let that run go;
   - a revert past a refresh uses the earlier prompt, byte for byte;
   - the validator accepts a format-9 run with fallbacks and refuses an
     attempt on a model the run never moved to;
   - a delegated child keeps its ceiling and inherited models after its
     parent's agent is edited.
6. **Deleted agent** (phase 6): a root's input waits and the session shows
   `agent_missing`; picking an agent runs the queued input after the
   handoff; restoring the agent runs it with no pick; a restart cut-off
   root ends `interrupted` and keeps its inputs; `send_message` to a
   subagent is refused with the message of section 7; its cut-off run ends
   `failed` and its parent gets the report; a cron fire and a webhook event
   record `Failed` and count toward `max_consecutive_failures`; an in-progress
   run finishes after its agent is deleted.
7. **Frozen data** (every phase): the corpora and the golden trees of
   formats 1 to 8 pass unchanged; format 9 gets its own.

## 14. Documents to update on landing

[Frozen context](frozen-context.md) (where the prompt is kept),
[forever sessions](forever-sessions.md) (`system_prompt_composed`),
[artifact ownership](artifact-ownership.md) (no `run_started` owners),
[model fallback lists](model-fallback-lists.md) (no pinned chain),
[restart recovery](restart-recovery.md) and
[held sessions](held-sessions.md) (`agent_missing`), the
[events reference](../reference/events.md) and its history formats, the
protocol and plugin changelogs, the sessions guide, and the spec index.
