# Event Reference

A session's history is `events.jsonl`: one JSON record per line, appended in
order. Subscriptions deliver the same records. The format follows the
[compatibility specification](../specs/compatibility-v1.md#8-session-history):
events and fields are added without a version bump, and only a change that
cannot be made additively bumps the history format.

## Records

```json
{ "engine_version": "0.5.0", "origin": "user", "session_id": "…",
  "run_id": null, "seq": 1, "timestamp": "…", "skippable": true,
  "payload": { "type": "…" } }
```

| Member | Meaning |
|---|---|
| `engine_version` | The writing engine's binary semver, on `session_created` and `run_started` only (older logs have it on every record): diagnostic metadata, not a compatibility gate |
| `origin` | Who authored this record (below) |
| `session_id` | The session; in a history format 8 log only on the first line, since the file names its session |
| `run_id` | Required and nullable: the run a run-scoped event belongs to, `null` for a runless one |
| `seq` | A positive physical sequence, strictly increasing down the file |
| `timestamp` | When the record was written |
| `skippable` | Present and `true` exactly on [audit events](#state-and-audit-events) |
| `payload` | The event, tagged by `type` |

`origin` is either `user` or `<class>:<slug>`, where `class` is `engine`,
`plugin`, or `client` and `slug` matches `[a-z0-9][a-z0-9-]{0,63}`. It
identifies the author of that individual event, not the component described
by its payload. For example, a diagnostic about a plugin can have origin
`engine:plugin-host`. Events caused by a client request carry that
connection's handshake origin, `client:<kind>-<instance id>` (see
[the handshake](protocol.md)); the headless CLI's in-process runs use
`client:headless`. A run cancelled through `run.cancel` records the caller's
origin on its `run_finished`, and the engine's origin when it cancels on its
own. When tool-emitted additional messages are materialized as persisted
turns, their origin is `engine:tool-result`: the engine authors the durable
turn from a validated tool result, and the tool name remains payload context.

The first record is always `session_created`. It carries `history_format`
(currently `8`, the `HISTORY_FORMAT` constant of `cookie_agent_protocol`),
and the optional `short_id`, the tree-unique model-facing handle. Events on
the wire carry whole values whatever the log's format, so a client reads a
`session_created` of any format.

## Reading a log

Writers are strict: every appended record passes validation (bounds, required
fields, grammar, and the cross-event checks below), including a `skippable`
that agrees with its payload's class. Readers are tolerant, since a newer
build may have written the log. Each line is read on its own:

- A fully readable record loads normally. **Members this build does not know
  are ignored**, in the envelope (on the first line too) and at any depth of
  the payload: they are what a newer build added.
- A known event with an absent or type-mismatched optional field loads with
  that field defaulted and an in-memory degradation diagnostic.
- A record with a broken required field, corrupt JSON, or a failed record
  check is skipped with a diagnostic.
- **An event type this build does not know** is skipped silently when its
  record says `skippable`. Without `skippable` it is a state event from a
  newer build: the record is skipped with a diagnostic naming its type, and
  the session is **render-only**. It opens and can be viewed and subscribed,
  but nothing appends to it: `run.start`, `session.submit_input`, revert,
  fork, compaction (manual or automatic), title generation, and every other
  change fail with error code `session_requires_newer_engine`, and
  adopting it repairs nothing.
- Sequence numbers must increase strictly. Gaps are retained and reported,
  one bounded diagnostic per contiguous missing range. **A sequence that does
  not increase ends the readable log at that line**: what follows is not
  read, a diagnostic names the line, and the session is render-only as
  above, except that changes fail as a broken sequence. Nothing is cut from
  the file.

Records that decode are then checked against each other: runs, attempts,
turns, tool calls, approvals, internal agents, delegations, and admitted
input must agree with the records they name. **A record that fails such a
check is quarantined** instead of failing the open: it is left out like a
skipped record, with a `quarantined: …` diagnostic (the first 64, then one
that counts the rest), and every record that depends on it is excused the
same way a dependent of a skipped record is. Appends stay strict: a new
record must pass every check against what the log holds. A delegation whose
stored records the delegation store cannot verify becomes unrecoverable on
its own, and the tree still loads.

Nothing derived is recomputed on read. Stored approval operation
fingerprints and delegation request fingerprints are trusted, and the size
caps writers keep to that no schema states (a tool result's output,
metadata, and display budget, a model turn's serialized size, native replay
payloads, a diagnostic's detail, a delegation's seeded-context total) bound
only what is written. Bounds a schema states stay part of the type.

A `metadata` cache that does not decode is rebuilt from `events.jsonl`, so
the session stays listed; `subagents/index.json` likewise rebuilds from the
tree.

### What survives a newer build

A loaded log keeps the bytes it was read from. Rewriting a log whole — a
fork, or a conversion — copies every line it read as it was written: a record
this build reads in full keeps the members it does not know, and a skipped
event, a quarantined record, or a degraded one survives as well. A fork sets
only each copy's `session_id` to the new session's; records appended since the
log was read are written as this build serializes them. The exception is a
fork's source's delegation records, which it leaves behind with its subagents
(see [Delegation](#delegation)): each becomes a `record_omitted` written by this
build, so what a newer build added to one goes with it. Artifact liveness
(what a revert may delete, and what a fork links into its own tree) scans the
lines as they were read, so a reference inside an unknown event or an unknown
member keeps its artifact: both an `artifact://sha256/<digest>` anywhere in a
string and an `ArtifactRef` object (`sha256`, `byte_length`, `media_type`)
count.

### History formats

The first record decides whether the log opens at all. Without a readable
`session_created` the session cannot open: the engine reports an
unsupported-era or corrupt-log error. A `session_created` without
`history_format` was written before history formats and is not read. A
higher `history_format` than this build's fails with
`session_requires_newer_engine`. Format 7 is read and appended to as it is
(its records are format-8 records that spell everything out). A lower one is
**converted** to this build's format by the chain of converters it ships,
one per format step, each a function from the old log's JSON lines to the
new one's:

- A read-only open converts in memory and leaves the files alone.
- Taking a tree for writing converts the whole tree under its lock first:
  the root's log, every child's, and their `metadata` caches. Each new file
  is written beside its original and synced; only once every log converted
  does each original become `events.jsonl.v<N>.bak` (`N` its old format) and
  the new file take its place, and `subagents/index.json` is rebuilt by the
  next tree load. A failure leaves every original untouched.
- [`cookie sessions upgrade`](../sessions/index.md#history-formats) converts
  the trees on disk up front.

A daemon's start converts the whole store once, before it accepts
connections, and records the format in `sessions/layout.json`; those
backups go once the record is written ([Session storage
layout](../architecture.md#session-storage-layout)). Backups a later conversion
makes, when a tree another process held at that start is taken, are kept
until you delete them. The format bumps only for a change that cannot follow
the additive rules below.

The formats:

- **1**, the format the protocols froze with.
- **2** keeps a record's large values in the tree's `blobs/` folder, each
  named by the SHA-256 of its content, so a log holds less:
  - a tool result's `output` longer than 8 KiB keeps its first 2 KiB (cut
    at a character boundary) as `output`, its byte length as
    `output_bytes`, and `output_blob`, the blob's reference; a display
    stored as ranges of the output keeps ranges of the whole output;
  - the result's `display`, and each part of its `metadata` (an ACP
    agent's `raw_output` and `raw_input`, say), whose JSON is longer than
    8 KiB move whole: an object of the metadata only once the large members
    inside it moved and it is still that long, and the metadata itself the
    same way. `moved_values` lists them, each `{"pointer", "value_blob"}`,
    `pointer` a JSON pointer into the result, in the order they moved;
  - `acp_session_updated`'s `commands` and `options`, and `run_started`'s
    `agent.fallback_chain` and each internal agent's `fallbacks`, become
    `<member>_blob` when their JSON is 512 bytes or more, the blob holding
    that JSON, so a list repeated across records is stored once.
- **3** stores an image an ACP tool returned once: a string in a tool result's
  `metadata.acp.raw_output` that is entirely the canonical base64 of a file in
  `blobs/` is `artifact://sha256/<digest>` instead, which encoding that file
  again turns back. The rest of the raw output is unchanged. A store's conversion
  deletes the blobs that held the base64 when its backups go; `blobs.obsolete`
  beside the root's log lists them until then.

  A reference is `"artifact://sha256/<digest>"`, so a fork takes the blobs
  its history names along and a revert collects the ones only its dropped
  records named, as for any artifact; `blobs/` replaced the tree's
  `artifacts/` folder and holds both. A blob is synced before the log
  record that names it: a record whose blob is missing or does not match
  its digest is skipped with a diagnostic, never read short. Readers read
  every value back, so clients, plugins, model replay, compaction, and the
  approval reviewer see whole records; nothing on the wire changed. The
  converter from format 1 (`v1_to_v2`) moves the same values, and also
  moves `artifacts/` to `blobs/`.

  The converter also stores an ACP agent's live state as a format-2 writer
  does ([Live-only stream output](#live-only-stream-output)): an
  `acp_session_updated` that holds only a `tool_presentation`, a `context`,
  or both is live state. A call's last presentation goes into its
  `tool_call_terminated` as `presentation` when it differs from the start's;
  a call with no end record keeps the record of its last presentation. The
  context record in effect at each `model_usage_recorded` and `run_finished`
  (a reply's footer and the run's end read it), and at the log's end,
  stays. Every other live-state record becomes a `record_omitted` at its
  sequence, run, and time, and a record that stays keeps only the member it
  stays for. A client folds a converted log to the same transcript as the
  original.
- **4** renames three permission actions and drops one
  ([tool naming](../specs/tool-naming.md) section 5.2): in every object
  with an `action` member and an `effect` or `resource` member (the rules
  of the agent snapshots in `session_created`, `run_started`, and
  `delegation_reserved`, session overlays, and approval grants), `webfetch`
  is `web_fetch`, `delegate` is `subagent`, and `attach` is `machine`, and
  a rule whose action is `list_runtimes` is gone from its list, since that
  tool declares no permission. Nothing else changes.
- **5** prefixes cron job and webhook IDs ([tool naming](../specs/tool-naming.md)
  section 6.1.1): a bare ID (eight lowercase letters and digits) takes
  `cron_` in every `job_id` member (`session_created`'s `cron`, a
  `cache_expiry` checkpoint reason) and `wh_` in every `webhook_id` member
  (`session_created`'s `webhook`); a producer owner's `source` of
  `cron:<id>` or `webhook:<id>` becomes `cron:cron_<id>` or
  `webhook:wh_<id>`; and a thread prompt's envelope `origin`,
  `engine:cron-<id>` or `engine:webhook-<id>`, becomes
  `engine:cron-cron_<id>` or `engine:webhook-wh_<id>`. Nothing else
  changes. `crons.json` and `webhooks.json` go to version 2 with the same
  rewrite when a daemon reads them.
- **6** requires [tree-local artifact ownership](../specs/history-format-6.md).
  The converter from 5 changes only the creation stamp. The store migration
  builds and validates ownership separately, under the tree's owner lock.
  Older writers cannot adopt a format-6 log to append events. This does not
  make concurrent mixed-version access safe: [stop all older writers before
  converting a shared store](../sessions/index.md#history-formats). The event
  and protocol shapes are unchanged.
- **7** stores goal requirements with statuses, not boolean checklist items.
  The converter changes `goal_checklist_revised.items` to `requirements`,
  maps `finished: true` to `completed` and `false` to `pending`, and adds
  empty requirements and `introduced: false` to old activations. Recorded
  transitions, model conversations, and event timestamps stay unchanged.
  When an owned format-6 tree is converted, its artifact ownership byte
  positions are rebuilt under the tree's lock before resealing.
- **8** stores [lean records](../specs/lean-session-log.md): a line leaves
  out `session_id`, but on the first line, and a payload may list in
  `same_as` the values it repeats, each restored from a JSON pointer into
  itself or into an earlier record of the log that was still open when it
  was written (`seq`, whose line starts `back` bytes before this one),
  optionally a byte `range` of a string between literal `before` and
  `after`. A tool call's title and primary argument copy its arguments, an
  approval request copies its call's command, and an evaluated
  `approval_step` copies the request's evaluations. Readers restore every
  value before typing the record; a reference that does not resolve makes
  its record unreadable, as a missing blob does. A format-7 log is not
  converted: a format-8 build keeps appending format-7 records to it. The
  converter from 7 changes only the creation stamp.
- **9** keeps a session's own settings (its model pick, permission rules,
  tool exposure, and a root's permission mode and tree grants) in
  `settings.json` beside its log, and copies no shared setup into the log
  ([session settings](../specs/session-setup.md)):
  - `run_started` holds only `client_run_id`, `selection`, and
    `input_through_seq`: no agent snapshot, internal agents, or revisions,
    and no blob;
  - the run's system prompt is a `system_prompt_composed`, written when a
    run composes a prompt that differs from the one in force, which stays
    in force until the next; `prompt_blocks_recorded` is not written;
  - `session_created` keeps `creation_selection` and drops
    `creation_agent`; a delegated child records `delegation_ceiling` and
    `inherited_models` instead. `delegation_reserved` drops `child_agent`
    and `revisions` and records the child's `selection` and
    `inherited_models`;
  - `session_model_selected`, `permission_mode_set`,
    `session_permission_overlay_set`,
    `session_permission_suggestions_set`, `session_tool_exposure_set`, and
    `tree_approval_grant_committed` are not written.

  No log is converted. A log of format 7 or 8 opened for writing gets its
  `settings.json` from its setting events and then a
  `history_format_raised { history_format: 9 }`, after which it reads as
  format 9; the records before it keep their format. A read-only open
  derives the settings in memory. Logs of format 6 and older convert to
  format 8 and are then raised the same way.

Changes to events follow the additive rules of
[Compatibility](compatibility.md#session-history).

Terminal tool-result truncation and `tool_output_elided` references use the
[retained-output readback lifecycle](tools.md#retained-tool-output).

## State and audit events

Every event type is a **state** event or an **audit** event. A state event is
read by the projection, model history, delegation recovery, goals, producers,
approvals, or usage; an audit event changes none of them, so an older reader
may skip it. Writers stamp `skippable` on audit events. Live-only events are
never stored.

| Event | Class | Run scope | Records |
|---|---|---|---|
| `session_created` | state | runless | The session's creation: origin, handle, workspace, selection, revisions, `history_format`; in format 8 and older also the agent |
| `history_format_raised` | state | runless | The log reads as `history_format` from here on (6.1.0): appended once, when a build of that format first opens for writing a log whose `session_created` names an older one; the records before it keep their format ([session settings](../specs/session-setup.md)) |
| `session_permission_overlay_set` | state | runless | The session's permission overlay (format 8 and older; format 9 keeps it in `settings.json`) |
| `session_permission_suggestions_set` | state | runless | The session’s suggestion presets; no active rules change (format 8 and older) |
| `session_tool_exposure_set` | state | runless | The session's tool group and skill choices, whole (format 8 and older) |
| `runtime_attached`, `runtime_detached` | state | runless | The session's [runtime attachments](#runtime-attachments) |
| `skill_loaded` | state | either | A loaded skill body |
| `skill_invocation_noted` | audit | either | A repeat of an identical skill load |
| `session_title_committed` | state | either | A title change |
| `session_project_set` | state | runless | The root session's [project](#projects) |
| `permission_mode_set` | state | runless | The root session tree's [permission mode](../concepts/permissions.md#modes-and-approvals), restored when the tree loads (format 8 and older) |
| `acp_session_started` | state | either | The ACP session the session's [ACP agent](../specs/acp-agents.md) talks in: new, resumed, or loaded; `seeded_by_checkpoint` names the checkpoint whose summary a new session's first prompt carried, when another agent's turns came before it ([switching agents](../extend/acp-agents.md#switching-agents)) |
| `acp_session_updated` | state | either | What the ACP agent reported of its session: its commands, options, or plan; a notice; input steered into its turn; the starting options the session was created with; the context use a run ended with; or, in an older log, a tool call's new presentation and every change of its context use |
| `elicitation_requested` | state | run | An agent of the run asks the user a question, a form or a URL (see [Questions](protocol.md#questions)) |
| `elicitation_resolved` | state | run | How the question was answered: accept, decline, or cancel, by whom, and an accepted form's values |
| `delegated_attachments_added` | state | runless | The attachments a root's subagent brought that the root did not record yet ([delegated attachments](#delegated-attachments)) |
| `agent_md_loaded` | state | run | The root `AGENTS.md` context of the daemon user, a project, or one workspace |
| `scoped_agent_md_loaded` | state | run | Directory instructions or a reference to an already-visible body, after a native tool round |
| `memory_loaded` | state | run | The [memory snapshot](#memory-snapshots) the model sees from this run on |
| `memory_changed` | audit | run | A model's memory tool saved, edited, or deleted a memory. Only older logs have it: the memory tool's own row now shows the change, and a client folds this event into the call it follows (a line of its own only when it follows none) |
| `diagnostic` | audit | either | A notice about the engine, a plugin, or a runtime |
| `record_omitted` | audit | either | A record its writer deliberately did not carry over |
| `goal_activated`, `goal_checklist_revised`, `goal_lifecycle_changed` | state | runless or run | The session goal |
| `producer_message_accepted`, `producer_message_discarded` | state | runless or run | A producer message's body; its withdrawal |
| `producer_message_admitted`, `producer_messages_claimed`, `producer_messages_released`, `producer_message_consumed` | state | run | A producer message's delivery |
| `message_injected` | state | run | A message `agent_before_start` injected |
| `user_input_admitted` | state | run or runless | A steer waiting for the next turn |
| `user_input_submitted` | state | run | Input that became model history |
| `user_input_transformed` | audit | run | A `user_before_input` rewrite of direct input |
| `user_input_recalled` | state | run or runless | A withdrawn admission |
| `user_input_applied` | state | run | Where an admitted input took effect |
| `user_input_queued`, `user_input_queue_recalled`, `user_input_queue_voided` | state | runless | The [queued-input lane](#the-queued-input-lane) |
| `session_model_selected` | state | runless | The session's model selection (format 8 and older) |
| `delegated_context_seeded` | state | runless | A child's inherited context |
| `run_started`, `run_finished` | state | run | A run's start and end |
| `model_attempt_started`, `attempt_abandoned`, `model_fallback` | state | run | A model attempt's lifecycle |
| `model_request_prepared`, `model_tools_published`, `model_output_started`, `model_replay_evaluated` | audit | run | Request and streaming bookkeeping |
| `tool_round_started`, `deferred_tools_announced`, `tools_availability_announced` | audit | run | [Deferred tools](#deferred-tools): a tool round's eager tools, what the model was told it can load, and which of the round's tools left or came back |
| `prompt_blocks_recorded`, `prompt_blocks_announced` | audit | run | [Prompt blocks](#prompt-blocks): where a run's prompt carries its blocks (format 8 and older), and what changed since |
| `context_refreshed` | audit | run | [Prompt blocks](#prompt-blocks): the context before the conversation was composed again between compactions, and why |
| `system_prompt_composed` | audit | run | [Prompt blocks](#prompt-blocks): a run composed a system prompt that differs from the one in force, at its admission or at a checkpoint inside it |
| `reviewer_turn_recorded` | state | runless | A turn of the [approval reviewer's own log](#approvals), which only that log holds |
| `model_turn_committed`, `model_usage_recorded` | state | run | A committed turn and its usage |
| `native_replay_cut` | state | run | Reasoning at or before `through_seq` is no longer replayed, because the request before it changed since it was made; see [Stale reasoning](#stale-reasoning) |
| `image_limit_learned` | state | run | A model refused an attempt for its images (5.2.0); later requests to the same provider model within the context keep their images within `max_count` images or `max_bytes` bytes, removing the oldest ([image limits](../specs/image-limits.md)) |
| `automatic_runs_held`, `automatic_runs_resumed` | state | runless | A [held session](../specs/held-sessions.md): its automatic runs stopped (`stopped`, `failing`, or `restarted`, see [Restart recovery](protocol.md#restart-recovery)), and the resume that cleared it |
| `tool_call_started`, `tool_call_terminated`, `tool_output_elided`, `tool_call_linked` | state | run | A tool call's lifecycle |
| `delegation_reserved`, `delegation_progressed`, `delegation_finished` | state | run | A [delegation](#delegation) on the parent |
| `delegate_child_terminated` | state | runless | A delegation ended the child before it ran |
| `approval_requested`, `approval_finalized`, `tree_approval_grant_committed` | state | run | An [approval](#approvals); format 9 keeps the tree's grants in the root's `settings.json` instead of `tree_approval_grant_committed` |
| `approval_step` | state; audit for `doom_loop` | run | An approval step |
| `internal_agent_started`, `internal_agent_usage_recorded`, `internal_agent_finished`, `internal_agent_fallback` | state | run | An internal agent invocation |
| `context_checkpoint_committed` | state | run | A [compaction checkpoint](#compaction-checkpoints) |
| `text_delta`, `reasoning_delta`, `internal_agent_text_delta`, `native_compaction_started`, `native_compaction_finished`, `tool_call_progress`, `acp_live_update` | live-only | run | [Stream output](#live-only-stream-output) |
| `run_preparing` | live-only | runless | [A requested run's start waits](#run-preparation) (since client protocol 4.2.0) |

## Live-only stream output

`text_delta`, `reasoning_delta`, `internal_agent_text_delta`,
`native_compaction_started`, `native_compaction_finished`,
`tool_call_progress`, `acp_live_update`, and `run_preparing` are live-only. The engine
delivers them to event subscribers and plugins as they stream but never
appends them to `events.jsonl` or to a session's in-memory log, and a stored
record carrying one fails validation. Their durable record is the committed
turn (`model_turn_committed`), the tool termination (`tool_call_terminated`,
with its retained output and, for an ACP agent's call, its final
presentation), the internal agent's terminal event, and the context use an
ACP run stores before its end. A replay or a reload therefore sees finished
turns only.

A view that attaches while output streams does not start from a fragment: the
daemon keeps each session's output still in flight in memory, and a tail
registered by a subscription without a cursor (one that replayed the whole log)
first receives it as live-only messages positioned after the durable tip it
replayed to. A subscription that resumes from a cursor does not, since its
reader may already hold part of that output; its later deltas continue it.
It gets only an ACP agent's live state, whose values are whole. Each open attempt's text and reasoning arrive as
one `text_delta` or `reasoning_delta` per uninterrupted run of a kind, in
order; each running tool as one `tool_call_progress` carrying its latest
`message` and its live display so far as one `replace` delta (within the
64 KiB budget); a running provider-native
compaction as its `native_compaction_started`; and a streaming compaction
summary as one `internal_agent_text_delta`; an ACP agent's live state as
one `acp_live_update` per open call's newest presentation and one with its
newest context use. Later deltas append as usual, and the durable record
replaces it all as before. Output a daemon restart cut off is not kept.

`acp_live_update` ([store locks and durability](../specs/store-locks-and-durability.md)
section 4.3) carries an ACP agent's live state, each member the whole new
value: `tool_presentation` (`tool_call_id`, `presentation`), a running
call's newest title, hint, primary argument, arguments, and preview, which
replace the call's own (its tool identity stays); and `context` (`used`,
and `size` when the agent reports its window), its context use. A client
applies it as it applied those members of `acp_session_updated` before.
The call's `tool_call_terminated` stores its final `presentation` when it
differs from the one `tool_call_started` stored, and the run stores one
`acp_session_updated` with the `context` it ended with, before its
`run_finished`, when that changed since the last stored. Being whole
values, the daemon also sends a subscription that resumes from a cursor
the newest of each, and keeps a call's until its end and the context use
until its run's end. A client that does not know the event drops it, and
sees a call's refined presentation when the call ends and the context use
once per run.

`internal_agent_text_delta` (`invocation_id`, `text`) streams the compaction
agent's summary text. Other internal agents do not stream.
`native_compaction_started` and `native_compaction_finished` (`resolved_model`)
bracket a provider-native compaction call, whether or not it succeeds; a
committed `context_checkpoint_committed` is the durable record of a success.

### Run preparation

`run_preparing` (`client_run_id`, `stage`; since client protocol 4.2.0,
[send feedback](../specs/send-feedback.md)) says that the start a client
asked for with `session.submit_input` still waits, and on what: a step of
preparing the run that takes more than a moment publishes it, runless, before
`run_started`. `stage` is open, tagged by `type`: `waiting_for_session` (a
compaction or another start holds the session), `starting_runtime`
(`runtime`), `connecting_mcp`, `running_plugins`, or `reading_instructions`;
a client that does not know a stage shows a generic one. Nothing follows it
when the start fails: the request's error says why. It is not kept for a
later subscriber.

`model_output_started` (`attempt_id`, `kind`: `text` or `reasoning`) is the
durable trace of streaming. The engine appends it before the first delta of each
streamed part: an attempt's first output and every switch between text and
reasoning. Views use it to keep an attempt that is already streaming ahead of
inputs admitted meanwhile, and to time thinking identically live and on replay
(each reasoning part runs from its mark to the next mark or the commit).

A stored record of a live-only payload fails validation, so the reader skips it
with a diagnostic like any other invalid record.

## Goal and producer contracts

Goal and producer state is projected independently from model summaries. The engine
serializes mutations, message acceptance, and admission through the session actor.
Goal activation and producer acceptance persist an otherwise buffered session,
even before its first model request.

| Event | Payload fields | Run scope |
|---|---|---|
| `goal_activated` | `goal_id`, `objective`, `requirements`, `introduced`, `revision`; optional `selection` | Runless allowed |
| `goal_checklist_revised` | `goal_id`, `requirements`, `revision` | Runless allowed |
| `goal_lifecycle_changed` | `goal_id`, `status`, `revision`; optional `requirements`, `reason`, `selection` (resume only) | Runless allowed |
| `producer_message_accepted` | `message_id`, `producer_owner`, `mode`, `idempotency_key`, `description`, `body` (user content, text parts only); optional `reminder`, `retained_output` | Runless allowed, including during an active run |
| `producer_message_admitted` | `message_id` | Requires the destination run |
| `producer_messages_claimed` | Nonempty `message_ids` | Requires the admission run; envelope `seq` identifies the claim |
| `producer_messages_released` | Positive `claim_seq` | Requires the claimed run |
| `producer_message_consumed` | `message_id`, `run_id` | Requires matching envelope `run_id` |
| `producer_message_discarded` | `message_id`; optional `producer_owner`, optional `reminder` | Runless allowed |

`GoalId` and `ProducerMessageId` are durable UUID identities. A `GoalItem`
contains only a nonblank `description` and `status`: `pending`, `in_progress`,
or `completed`. An unknown status is unmet. Unknown members are ignored by
readers and refused by commands. Each accepted goal mutation advances the
engine-owned revision and sets `updated_at` from the event timestamp;
`started_at` comes from activation. An activation with `introduced: true`
records that the model already received the start text as a tool result.
Otherwise a committed model input covering the first reminder records the
introduction. Queuing, claiming, or discarding a reminder does not.

A checklist revision replaces the ordered list without changing lifecycle.
A lifecycle event can carry a replacement and a reason with `completed` or
`blocked`; the entire event folds or none of it does. Completion requires a
nonempty list whose requirements are all completed, and new completions and
blockers require a nonblank reason. A blocked goal can be resumed with its
blocker reason as context, or cancelled. Only active goals accept new model
updates; converted history can still contain checklist revisions or
completions while paused, and completions without a reason.

While the goal is active, `SessionMeta.waiting_on` lists `goal`, so a rebuilt metadata cache keeps it. An event the goal
projection rejects changes nothing there either.

`ProducerOwner` is tagged by `type`: `external { source, name }` (a plugin's
or a runtime's named producer),
`delegation { invocation_id }`, `goal { goal_id }`,
`goal_control { goal_id }`, `agent { session_id }`, `tool { tool_call_id }`, or
`subagent { session_id }` (a child's `<subagent_report>`, keyed by its run ID), or
`acp_agent { agent }` (the session's ACP agent starting work on its own, a
message recorded to start the run that shows it and never sent to the agent), or `restart {}` (the engine's
[restart notice](protocol.md#restart-recovery), keyed `restart:<run ID>` by
the run a daemon restart ended). The enum
is open: a kind a reader does not know reads as `unknown`, and the engine
never writes that. It identifies a specific
stable owner, not a volatile registration or merely an owner kind. Accepted events
are the sole authoritative message body/mode storage, including deferred queue
sends while a run is active. Registration records are never session events.
`GoalControl { goal_id }` owns engine-authored pause/cancel steering, not goal
continuation reminders. These accepted messages survive goal-controller teardown
and reminder invalidation. Accepted agent-owned messages carry `agent_hop`
metadata for the messaging loop guard. It is present exactly on agent-owned
messages, is not rendered in the agent-visible envelope, and does not
participate in idempotency comparison.
`Tool { tool_call_id }` owns the single `<background_result>` of that tool
call once it ran in the background. Its accepted message carries the call's
captured output as `retained_output`, the same shape a tool result uses, and the body
previews it the way a tool result does. Recording the reference on the event is what keeps
those artifacts alive; plugins cannot supply `retained_output`.

The optional accepted-event
`reminder: GoalReminderIdentity { goal_id, revision, kind }` identifies a goal
reminder; if present, its goal must match the goal owner. `kind` is the required
`started` or `continuation`. Its
body must contain the full objective and checklist, including finished items and
revision. Each continuation attempt has a fresh message ID/idempotency key even
at an unchanged revision. A consumed reminder cannot suppress later continuation.
New goals use `started` until a same-goal reminder is covered by committed model
input; acceptance, claims, discarded startup messages, and lifecycle-control
notifications alone do not switch subsequent reminders to `continuation`.

Producer descriptions are compact, human-facing text; the full `body` remains
model-facing. An absent description is empty, and clients then fall back to a
truncated body.

`producer_message_admitted` links the accepted body to a run without duplicating
user-input storage or changing existing input events. Its physical sequence is
covered by `model_turn_committed.input_through_seq`. Admission is not consumption:
append `producer_message_consumed` only after a committed turn covers the admission
in that same run. Recovery repairs missing consumption markers from committed
coverage; an uncommitted API attempt remains retryable. Queue acceptance does not
create a forbidden runless pending user input during an active run.

`producer_messages_claimed` durably reserves admitted messages at the actor
boundary before request preparation/dispatch. The claim's envelope sequence is
its token, not evidence that the provider received input. Projection requires
unique accepted, admitted, unconsumed, undiscarded message IDs belonging to the
claim's run. Claims cover compaction, hooks, streaming, and model commit.
`producer_messages_released` references the claim sequence in the same run and
removes that claim. Failed or cancelled attempts release their reservation;
recovery also releases surviving claims. Once all claims are released, an
unconsumed, undiscarded message returns to waiting and the queue strip. Consumed
messages remain consumed after release. Claim/release is not consumption and
does not establish exactly-once model execution.

Discard is separate from consumption and is a generic durable producer-message
event, not restricted to goal reminders. `discard(session, message_id)` checks
the caller's ownership against the accepted message, including after its producer
unregisters. Owned already-discarded retries are idempotent; cross-owner discard
is rejected. Only unclaimed waiting messages qualify, including admitted messages
not yet claimed. Consumed or claimed messages reject discard, even before actual
provider dispatch; absence of a consumption marker is not proof that a message
is retractable. The actor serializes discard against claim acquisition.
Durable discard removes the message from pending
delivery/readiness and the queue strip, and replay must not restore it as pending.
Goal reminder invalidation still checks its identity; it does not authorize
discarding another owner's real message.

Projection requires the discard's `producer_owner` to exactly match the
accepted owner; a supplied `reminder` must also match. A discard of a consumed
or claimed message is rejected. Claimed messages are hidden from the waiting strip until
release makes them eligible again; in-flight input cannot be retracted.

Missing/corrupt optional reminder metadata follows the existing best-effort
reader, with degradation diagnostics. Engine projection must quarantine invalid
goal-owned reminder records rather than reclassifying them as real sends.
Cross-event ownership, at-most-once consumption, and commit coverage are engine
invariants, not properties a single-event decoder can verify.

Goal state and unconsumed messages must survive compaction. Fork copies durable
branch data, never registrations; revert reconciles only the visible branch.
Failed/disabled recovery notices are runless `diagnostic` events whose `source`
is the producer source and whose `kind` is `recovery_failed` or
`recovery_disabled`, not persisted readiness/registration records.

## Event details

`model_replay_evaluated` now records only warnings about discarded replay
artifacts, even if the model request succeeds. Clean attempts write nothing.
Each warning names one example history index and its discard reason. The engine
remembers recent model/reason pairs in the run so they are not logged on every
attempt. A record carries at most 16 warnings and has no `base_attempt_id`.
Failure to write this diagnostic does not fail the run or change its context.

Older logs can contain routine decisions and `base_attempt_id`. In those logs,
the base names an earlier attempt of the same run and model, and the full list
is the base's list followed by this record's `ordered_decisions`. Without a
base, the older writer stored the full list. These records remain readable.

Model errors continue to be recorded on `attempt_abandoned`. The optional
[failed request capture](../engine/models.md#model_diagnostics) keeps the
encoded body out of the event log.

`agent_md_loaded` is a run-scoped root-session event stamped
`engine:agent-md`. `entries` carry a display source, UTF-8 content and byte
length. For a workspace, `attachment` names the runtime attachment and
`workspace: { machine, workspace }` (client 3.4.0) records the machine and
canonical workspace path; its file path is relative to that workspace.
Daemon files use `attachment: "global"`: `user: true` (3.4.0) identifies
the daemon's user/preset file, and `project: { id, name }` (1.8.0)
identifies the session's project file. Both 3.4.0 fields are optional on
legacy records. The model reads user, project, and workspace sources in
that order, replayed from the latest run or its fresh checkpoint.
A checkpoint without `context_fresh` pins that turn alongside
loaded skill bodies. See
[System Prompt Composition](system-prompt.md#agentsmd-context-turn).

`scoped_agent_md_loaded` (client 3.5.0, plugin 3.4.0) is a separate state
record. `after_tool` names the result's tool call in the same run. Its
`delivery.source` carries `attachment`, `machine`, `workspace` (canonical
path), and `path` (the workspace-relative `AGENTS.md` path below the root).
The machine, workspace, and relative path identify the scope; the attachment
identifies the supplier. `delivery.sha256` is the digest of the exact file
bytes. `delivery.content` is the full UTF-8 text, or is omitted for a reference.
Native root replay places these records after all results of the tool round.
It ignores a record with no visible result, and a reference without a full
body visible in the active context. Checkpoints do not pin scoped deliveries.
The daemon appends these records after the tool round settles and before the next model request.

### Memory snapshots

`memory_loaded` is a run-scoped event stamped `engine:memory`, appended at a
run's admission (root or delegated, each in its own session's log) when the
run's memory changed: the [memory spec](../specs/memory.md#72-when-a-snapshot-is-taken)
lists when. Its members, each left out when empty or false:

| Member | Meaning |
|---|---|
| `delegated` | The snapshot was taken for a delegated run and holds only `agent` |
| `writable` | The run could see the memory write tools |
| `user` | `[{ category, description, keywords?, body }]`: user categories, whole, in name order |
| `user_omitted` | Names of the categories that did not fit |
| `user_listed` | `[{ url, description, keywords? }]`: categories the run's `memory` rules ask before reading, listed only |
| `agent` | `{ agent, memory?: { description, keywords?, body }, omitted?, listed?: { url, description, keywords? } }`: the run's agent and its file; `omitted` when the file did not fit; `listed` when the rules ask before reading it |
| `machines` | `[{ machine, attachments?, memories?: [{ url, description, keywords? }], omitted? }]`: the session's machines, each with an index of its memories, newest first, and how many more it has |
| `project` | `{ project, overview?: { description, keywords?, body }, memories?: [{ url, description, keywords? }], omitted? }`: the session's project, root runs only: its name, its overview whole when it has a body and fits, and an index of its other memories, newest first, and how many more it has |
| `rules` | A fingerprint of the run's `memory` rules reaching `global`; a run whose rules differ takes a new snapshot |

Each memory is in the event only as far as the run's `memory` rules allow
for its URL: whole when they allow it, listed when they ask, and left out,
uncounted, when they deny or do not match. An event without `agent` is
empty: memory is no longer available, and the model sees no memory turn from
then on. One with `agent` but no memory to show renders no turn either. History renders only the latest
`memory_loaded` of the log, as one user turn right after the `AGENTS.md`
turn, and compaction pins it like that turn; the text depends on the event
alone, so a replay shows exactly what the model saw. The stored event is at
most 128 KiB of JSON; its rendered text stays within 64 KiB. See
[System Prompt Composition](system-prompt.md#memory-turn).

### Projects

`session_project_set { project? }` is a runless state event a root session
records when it moves into `project`, or out of any project when `project`
is absent, and with its creation when it is created in one. `SessionMeta.project` is its fold, so a rebuilt metadata cache keeps
it; a log without one reads as being in no project. Delegated sessions never
record it: they belong to their root's project. See
[Projects](protocol.md#projects).

### Delegated attachments

`delegated_attachments_added { child_session_id, attachments }` is a runless
state event a root session records when a subagent of its tree is created
with attachments the root records neither as its own nor as delegated
before, `global` aside. `attachments` are the new
ones, as the child named them, at least one. `SessionMeta.delegated_attachments`
is its fold, which keeps one entry per runtime, capability, and workspace and
only grows, so a rebuilt metadata cache keeps it; a log without one reads as
having none. A child that only inherits records nothing new. A fork leaves
it behind with its source's subagents, as `record_omitted`. See
[Where a root's subagents work](protocol.md#where-a-roots-subagents-work).

`diagnostic { source, kind, message, count?, detail? }` is a notice about the
engine, a plugin, or a runtime: something it turned off, could not do, or
dropped. `source` is `engine:<area>`, `plugin:<name>`, or `runtime:<id>`;
`kind` is a snake-case label (at most 64 bytes) that readers show whatever it
is; `message` is the nonempty text to show; `count` (at least 2 when present)
says how many occurrences the record coalesces; and `detail` is display-only
JSON of at most 16 KiB. Nothing but a view reads it. A diagnostic about a run
belongs to that run; any other is runless. The kinds written today:

| Source | Kind | Meaning |
|---|---|---|
| `plugin:<name>` | `interception_timeout`, `interception_crash` (the plugin was not connected or exited during the hook), `interception_rejected` (it answered with an error or a malformed result), `hook_blocked`, `invalid_modification`, `oversized_event`, `event_drop`, `context_mismatch`, `rate_limited` | A plugin's operational notice, coalesced by `count` |
| `plugin:<name>`, `runtime:<id>` | `recovery_failed`, `recovery_disabled` | A producer source cannot restore the external work it tracks; goal continuation is held |
| `engine:auto-compact` | `auto_compaction_disabled` | Automatic context compaction failed three times in a row and stays off for the rest of the run |
| `engine:cache-expiry` | `cache_expiry_compaction` | A compaction [before the prompt cache expired](../sessions/compaction.md#before-the-cache-expires) failed; it is not tried again until the session runs |
| `engine:agent-md` | `agent_md_too_large` | An `AGENTS.md` file is over the size limit and contributes no context; run-scoped, with `detail` `{ path, byte_length, attachment, instruction_source? }` |
| `engine:agent-md` | `agent_md_unreadable` | An instruction source failed to read; run-scoped with the attachment and instruction source, never the file bytes |


### Delegation

`delegated_context_seeded` is a runless creation event containing the bounded,
text-only user/assistant turns copied by `inherit_context`; it must precede the
child's first run and deterministically rebuilds the same initial model history
after restart.

The `delegation_*` records are durable control events on the parent session,
in the parent run. `delegation_reserved` contains the complete current delegate
request, the child agent snapshot (whose selected suffix is the child's
models), one cache strategy per entry of that suffix, its runtime revisions
when they changed (see [Runs and internal agents](#runs-and-internal-agents)),
the request fingerprint, and optional typed staged-skill provenance. The child
records its attachments, the root session's, with `runtime_attached` events at
creation. `delegation_progressed { invocation_id, stage }` records how far the
delegation got; `stage` is `started { child_session_id }` (the child session
was published), `run_started { child_run_id }` or `run_attached { child_run_id }`
(a new child run, or attachment to an already-running resumed child), or
`queued { position? }` (the child waits for a background slot). A stage this
build does not know changes nothing.

`delegation_finished { invocation_id, child_session_id, child_run_id?, status,
reason?, short_id?, preview, total_lines }` records the terminal status, the
optional recovery reason, and the child references, together with the teaser
transcripts render: `short_id` is the child's handle and `preview` the report as
[`[subagent_output]`](../engine/models.md#subagent_output) previews it, whole or its
first and last lines around an omission marker (at most 64 KiB; empty when no
child run started). One record per invocation lets repeated resumes of one
child each finish once. It is not model history: a foreground delegation's
result reaches the parent's model as its tool result, and a background one's as
the steer producer message the engine durably accepts for it (see
[Goal and producer contracts](#goal-and-producer-contracts)), so the result is
in history exactly once. Full output remains available through
`read_subagent_result`.

`delegate_child_terminated` is written runless to the *child* session when a
delegation ends it before it ran (cancelled or failed); it sets the child's own
status.

A fork does not take its source's subagents: they stay the source's. The
fork keeps the conversation as it was (the delegate calls and their results,
`tool_call_linked`, and the producer messages that brought the children's
reports, which read as any other message), but none of the `delegation_*`
records. Each is replaced, at its sequence and with its run, time, and origin,
by `record_omitted { omitted_type }` naming its type, so the sequence stays
contiguous. The fork has no children until it delegates itself, and
`read_subagent_result` refuses the source's children. Runtime revisions that
only a dropped `delegation_reserved` recorded go with it.

Engine startup projects delegation state while opening session logs. A reserved
or started delegation without a terminal event resumes or rolls back according
to its child and parent state. Recovery trusts the stored request fingerprint
and never computes it again; it is compared only when the same invocation is
reserved again. If best-effort reading skips a corrupt
delegation event, that delegation is not recovered, the parent session records
the diagnostic, and unrelated delegations remain recoverable.

### Runs and internal agents

`run_started.selection` names the run's agent, preset, and model; attribute
the run's turns to `selection.agent`. In history format 8 and older,
`run_started` also freezes the run's agent snapshot as `agent` (optional since
client protocol 6.0.0, and later formats do not write it). The snapshot's
`fallback_chain` lists the agent's models in fallback order, and
`selected_suffix_start` is where the run starts in it: the run's model is
that entry (its exact selection, variant included, equals the run
selection's), and its fallbacks are the entries after it. `session_created`
(`creation_agent`) and `delegation_reserved` (`child_agent`) carry snapshots
of the same shape, as optional as this one, and the snapshot has no schema
version. `session_created` also carries a delegated session's
`delegation_ceiling` and `inherited_models`, and `delegation_reserved` the
child's `selection` and `inherited_models`, when the writer records them.

In format 9 the engine resolves a run's agent, fallbacks, and internal
agents from the live registry at its admission and records none of them:
the run falls back along its agent's current list with its model first
([session settings](../specs/session-setup.md#61-at-run-admission)). A
run's first attempt names `selection.model`, each `model_fallback` moves
to a model the run has not already left, and each later attempt names the
latest fallback's `to`. Format-9 `run_started` and `delegation_reserved`
carry no `revisions`.

`session_created` records the seven revisions of the runtime the session was
created against as `revisions` (`runtime_revision`, `catalog_revision`,
`provider_state_revision`, `model_revision`, `agent_revision`,
`recipe_registry_revision`, and `manifest_revision`). `run_started` and
`delegation_reserved` carry `revisions` only when the run or the delegated
child was frozen against different ones than the latest the log recorded
before it; without the field, an event was frozen against those latest
revisions. Readers fold them in log order.

Each chain entry, like a model fallback of a frozen internal agent, is a
stored model binding `{ selection, provider_id, provider_model_id, adapter,
resolved, selection_fingerprint, blueprint_fingerprint, frozen }`. `adapter`
is the protocol adapter the binding speaks (such as `oven.openai.responses`),
and `resolved` is the model reference the run's attempts record:
`model_attempt_started` and `model_fallback` must name the `resolved` of the
entry at their fallback index, counted from `selected_suffix_start`.
`frozen` holds the complete binding (descriptor, request defaults, provider
options, credential and setup bindings, static headers) as an opaque value.
Loading a log never decodes it. The engine decodes it only to run the
binding again: manual compaction, title generation, and the history view of
the latest run, and the model fallbacks of that run's internal agents. When
this build cannot read it, that operation fails with
`unreadable_model_binding`; the session still opens, and a new run resolves
its models afresh as always.

`run_finished { outcome }` ends a run. `outcome` is `completed { final_text?,
silent? }`, `silent` set when the final text is a
[silent reply](../specs/silent-replies.md),
`failed { error, model_error?, resolved_model? }`, `cancelled { reason? }`, or
`interrupted { reason? }`; an outcome this build does not know reads as
interrupted. `internal_agent_finished { invocation_id, internal_run_id, kind,
outcome }` ends an internal agent invocation the same way, with
`completed { result }`, `failed { failure }`, `cancelled { reason? }`, or
`interrupted { reason? }`. `run_started.internal_agents` freezes the run's
internal agent definitions, one per kind, and an
`internal_agent_usage_recorded` of the run names the agent frozen for its
kind.

### Stale reasoning

A model that binds its reasoning to its prefix (Claude; see
[`reasoning_binding`](../extend/providers.md#provider-fields)) accepts a
replayed thinking block only while everything sent before it is unchanged
([frozen context spec](../specs/frozen-context.md)).

- `model_turn_committed` has an optional `prefix_fingerprint` on such a model: the SHA-256 of the system prompt, the
  eager tools, and every earlier message the request sent. Before each
  request the engine compares it with the request it is about to send.
- `native_replay_cut { through_seq, cause }` stops replaying the reasoning
  of every turn at or before `through_seq`. `cause` (1.61.0) says how the
  change was found: `refused` (the provider refused the request, which is
  sent again without it; the default for logs written before), `prefix_changed`
  (found before sending), `provider_dropped` (the provider dropped a block
  and said so), `compaction`, or `refreshed`. A value this build does not
  know reads as `unknown`. A `provider_dropped` cut keeps, in `dropped`
  (5.1.0), each block the provider named, as `{path, reason}`; the cut's
  row shows the reasons. `media_trimmed` (5.2.0) is a change found before
  sending that only the images the engine removed made
  ([image limits](../specs/image-limits.md)).
- A refusal's cut is written before the `attempt_abandoned` it recovers, so
  a client shows the cut instead of the failure. The clients show one
  quiet row for a cut, except after a compaction or a refresh, whose rows
  stand for it.
- A cut found at a run's start shows before the input the run took in
  (after the rows of the change that caused it), and so does a
  `provider_dropped` cut that came with the run's first reply, which the
  provider made without the thinking. Any other cut shows where it was
  written.
- A cut turn's replay decision is `reconstructed_normalized_history`.

### Approvals

`approval_requested` stores the request's `tool_call_id`, the call it gates,
whose `tool_call_started` carries the call's presentation, and its
`operation_fingerprint`, which the writer computes from the prepared operation
and readers trust as written.
An approval's lifecycle after its `approval_requested` is a series of
`approval_step { approval_id, step }` records and one
`approval_finalized { approval_id, outcome }`. `step` is
`evaluated { decision }` (the internal decision pipeline decided; a decision
of the approval reviewer carries its one-sentence `rationale` when it gave
one, and a failed review the reason `internal_agent_failed`),
`escalated { reason_code, expires_at? }` (it waits for the user until
`expires_at`, the window opening at this step; an earlier writer's request
carries the window instead),
`user_decision { client_response_id, decision, feedback?, session_rule?,
permission_overlay? }` (a client answered; `feedback` only with `reject`. On an
approve-once that also saves a rule, both `session_rule` and the resulting
`permission_overlay` are present), or `doom_loop { operation_fingerprint,
repetitions }` (the same operation was requested at least four times in a row);
a step this build does not know changes nothing. `outcome` is
`decided { decision }`, the final decision of policy, a grant, the reviewer, or
the user, or `cancelled { reason_code }`, the engine withdrawing the approval
(`request_cancelled`, `approval_expired`, `operation_changed`, or
`prepared_capability_lost`), which reads as a system decision that expired or
cancelled the request. An outcome this build does not know reads as cancelled,
so the operation is not approved.

The approval reviewer's conversation is rendered from these records and the
session's messages and tool calls, and kept in a log of its own
([The approval reviewer](../extend/agents.md#the-approval-reviewer)): a hidden
child session in the reviewed session's folder, `reviewer/events.jsonl`, which
no listing, tree, or client reads. After its `session_created`, each of its
records is `reviewer_turn_recorded { turn }`, one per
review the reviewer answered: `turn.request` and `turn.verdict` are the `user`
turn and the verdict as they were sent, `cut_seq` the reviewed session's
`approval_requested` of the call and `evaluated_seq` its `evaluated` step,
`entries` what the turn rendered since the previous one, and `cursor` what
the next review needs of the session's log before its cut. A turn with
`epoch` started the conversation over, holding the entries a later epoch can
still keep and the verdicts it carries forward; the log's window starts
there. A revert of the reviewed session drops the turns whose `evaluated_seq`
it cuts, and a fork copies those it keeps.

`permission_mode_set { mode }` is a runless state event of a root session:
its tree's permission mode changed to `mode`. Loading the tree restores the
newest one; a session without one is in `auto_approve`.

### Runtime attachments

The runless `runtime_attached` and `runtime_detached` events record the
session's [runtime attachments](../specs/runtimes.md#5-session-attachments).
`runtime_attached` carries the session-unique attachment `name`, the
`runtime_id`, the `capability` attached, the `kind` label the capability
declared (such as `global` or `coding`), and, when the instance has one, the
canonical `workspace` it reported.
`runtime_detached` carries the `name` it removes. The attachment set is the fold
of these events in log order; a session's creation writes one
`runtime_attached` per initial attachment together with `session_created`, so
both reach disk with the session's first persistence. A session created with
no attachment records no attachment event. Delegated children record their own
attachments.

### Other events

`record_omitted { omitted_type }` stands in for a record its writer
deliberately did not carry over, at that record's sequence, run (if any),
time, and origin; `omitted_type` is the left-out record's `type`. Its run, when
it has one, is a run the log started. Nothing reads it but a view. A fork
writes it for its source's [delegation records](#delegation), and the
conversion to history format 2 for each `acp_session_updated` that held only
an ACP agent's live state (without the origin): clients show no row for
those, and the display view leaves them out.

The runless `session_permission_overlay_set` event's `overlay`
contains the complete active rules keyed by `(action, runtime, resource)`,
including reviewer attribution, and the suggestion presets. An approval
answer can also carry the resulting overlay. The latest visible overlay
wins. `session_permission_suggestions_set` changes only the suggestion
presets and does not invalidate prepared permissions. These are ordinary
branch events: restart replay, revert, and fork need no sidecar file.

The runless `session_tool_exposure_set` event's `exposure` holds the
session's tool group and skill choices, whole: exact selectors and skill
names, each rule marked `from_project` when copied from the session's
project's defaults (see
[Tool groups and skills](protocol.md#tool-groups-and-skills)). The latest
visible event wins, recovered the same way.

`model_usage_recorded` follows a committed provider turn and
contains the positive `model_turn_seq`, agent ID, resolved model identity, and
Oven's normalized usage fields: inclusive input/output totals plus optional
uncached input, cache-read input, cache-write input, text output, and reasoning
output counts. A reported reasoning count of zero on a turn that streamed
reasoning text is recorded as unknown, together with the text output count
derived from it. The required `estimated_cost_pico_usd` stamps the
engine-selected price for that request: a number is priced, and `null` is
unpriced. `internal_agent_usage_recorded` stamps its price the same way.
The optional `cache_ttl` records how long the
provider keeps the request's prompt cache: `ttl_secs` (`0` never expires)
and `source`, `set` (cookie set it on the request), `declared` (a model's or
ACP agent's `cache_ttl`), or `assumed` (`fallback_ttl`, or a ChatGPT
sign-in's 30 minutes). It is absent when the request cached nothing past
its system prompt and tools, and in logs written before. Events a session
records while it compacts [before its cache expires](../sessions/compaction.md#before-the-cache-expires)
carry the origin `engine:cache-expiry` and are not activity: they do not
move the session's `last_activity`.
Usage rollups preserve stamped prices exactly and never price a record again.
Event-log validation requires its run, agent, model, and turn to
match and rejects duplicate records for one turn. Session, agent, and global
usage projections rebuild from these events after restart, revert, and fork.

`model_request_prepared` follows request assembly and all accepted model/provider request hooks.
Its `prompt_fingerprint` hashes the authoritative normalized request sent to the provider, while
`model_attempt_started` remains the earlier cancellation and lifecycle boundary.

`model_tools_published` comes just before `model_request_prepared` for the same
attempt and lists the `tool_names` sent with the request, after request hooks.
It is recorded only when the names differ from the session's latest visible
record, so an unchanged tool set adds nothing to later attempts. Validation
allows at most 1,024 names, each nonempty, at most 256 bytes, and free of
control characters; a request whose names do not fit is still sent, without
a record. `deferred_tool_names` (absent when empty) lists the
ones of `tool_names` the request sent [deferred](#deferred-tools) and not yet
loaded, each also in `tool_names`; the record is skipped only when both lists
match. The TUI and the web client show the latest record as a collapsible
tools block under the system prompt, split into provided and searchable tools
when the request deferred any.

### Deferred tools

Two records come before a request, after its run's input
([deferred tools in cookie](../specs/deferred-tools-cookie.md), and the
[stable prompt prefix](../specs/stable-prefix.md) for models that do not
defer):

- `tool_round_started` lists the eager tools the session declares until its
  next compaction, each as `name`, `description`, `parameters` (its JSON
  Schema), and optional `provider_options`, exactly as a request sends it.
  A runtime's tool also has `source` (`label`, its attachment or the label
  its provider composes under, and `tool`, its own name): until the next
  compaction it keeps its published name, and a tool that arrives with the
  same name takes its `<label>_<tool>` form instead.
  `prompt_groups` names the tool groups whose prompt sections the system
  prompt carries. A later record before the next checkpoint replaces the
  round, when the loader tools join it. Every session records rounds, on
  any model: a round tool that leaves the session stays declared until the
  next compaction, and a call to it is refused. Where nothing is deferred
  (an ACP agent whose harness searches its own tools), a tool that joins
  mid-round is sent up front at once.
- `deferred_tools_announced` carries `via_tool_call` (set
  where nothing loads the tools and `tool_call` runs them), and
  `added` and `removed`, lists of groups:
  `name`, `source` (`mcp`, `plugin`, or `builtin`, an open set), `tools`,
  and an optional `summary`; `untrusted` is retired and never set. Model
  history renders it in place as a user turn; only the first one since the
  latest checkpoint that adds groups explains `tool_search`, in the wording
  `via_tool_call` calls for, and a change of wording announces every group
  again.
- `tools_availability_announced`, on any model,
  carries `unavailable` and `available_again`, lists of groups: `name`,
  `source`, `tools`, an optional `machine` (absent: every machine), and,
  for a group that left one machine, `available_on`, the machines that
  still offer it. It names the round's tools that left since the round
  started, a machine of a routed tool included, once each, and those that
  came back while still declared ([session tool groups](../specs/session-tool-groups.md)
  section 8.2). Each round tool records its `group` and, when routed, the
  `machines` it was offered on, which is what the
  notice compares with. Model history renders it in place as a user turn
  until the next checkpoint or refresh; the clients show it as a
  transcript row.

A checkpoint starts the round, the announcements, and the loads over. The
first request after it records a new round, which declares the tools the
checkpoint folded (`folded_tools`), and announces every tool still
deferred afresh. In the messages the checkpoint keeps raw, announcements,
loader calls (`tool_search`, and `tool_load` in older history), and calls to tools the new round does not declare are
left out with their results; `tool_call` calls stay.

Both are audit events: an engine that does not know them defers nothing.
At most 1,024 tools a record, and 2 MiB for a round's tools. A tool result's
`loaded_tools` names the deferred tools it loaded (only the loader sets
it); its output reaches the model as text where the model cannot load
natively.

`tool_call_started` records the call's `presentation`: its `title`, an
optional `hint` label (for icons and grouping), an optional
`primary_argument`, `arguments` and `preview` display blocks (absent when
empty; clients then show the raw model arguments), and `tool`, which the
daemon fills: `name` (the name the tool's source knows it by),
`published_name` (the name the model called), and `source`, tagged by `type`:
`base`, `runtime { runtime_id, attachment, capability }`, `plugin { plugin }`,
or `mcp { server, runtime_id? }`. `source` is absent for a call that names no
tool the session offers. Today's runtimes report only the title and display
argument. It also records the single/named output declaration, including
arbitrary named streams, and `background: true` when the call's tool supports
the background, so a client may offer to move the running call there
(`run.tool_background`); the field is absent otherwise.
`tool_call_terminated` may carry `presentation`: the call's final title, hint, primary argument, arguments, and
preview, when they changed after its start (an ACP agent's call whose title,
kind, or arguments arrived later); they replace the start's, and its tool
identity stays.
`tool_call_progress` is live-only. It contains a control-free status `message`
and an optional UI-only `display` delta, tagged by `type`:

- `append { index, text, stream? }` appends `text` to block `index` of the
  live display, a `text` block, or a `terminal` block when the append names a
  `stream` (`stdout` or `stderr`), which extends that block's last segment of
  the stream or starts one. An append to the index just past the list creates
  the block. Today's tools send `append` to block `0`.
- `replace { blocks }` replaces the live display.

The terminal `result.display` replaces the live display.
A live `message` and an append's text are each bounded at 1 KiB. A call's
deltas share a cumulative 64 KiB budget (an append costs its text, a
replacement its serialized size), and its messages another. TUI state is
bounded and never reconstructs display by merging authoritative streams.

A result's `display` is a list of display blocks (see the [compatibility
spec](../specs/compatibility-v1.md#121-display-blocks)), sanitized by the
daemon and fit to 64 KiB serialized; blocks of a kind the daemon does not know
are dropped. An empty list shows nothing.

`events.jsonl` stores display text that repeats the result's `output` as
`[start, end)` byte ranges of `output` instead of a second copy, and the
daemon expands them when it reads the log, so clients and plugins always
receive whole blocks:

- a display that is a single whole `text` block found in `output` (a
  single-output tool's whole output) is stored as the result's
  `display_span` in place of `display`;
- otherwise a `text`, `markdown`, or `code` block's `text`, and a `terminal`
  segment's `text` (a shell's streams), may be stored as `text_span`, and a
  `file_excerpt`'s `lines` as `lines_span`: a range of `output` holding the
  lines one per line, each after its file line number and `: `, as `read`
  numbers them.

The writer uses a range only when expanding it gives back the same text, and
never inside a block of a kind it does not know.

The result a call commits when it moves to the background carries
`background { state, by, job? }`: `state` is `job` (the call runs as
background job `job`) or `self_reporting` (the work, such as a subagent,
reports itself); an unknown state still means the call is backgrounded. `by`
is `model` or `user`. Only the daemon sets it; it drops one a tool returns.

Authoritative output chunks go to runtime capture before completion, not into
unbounded event records. Terminal `retained_output` contains ordered per-stream
byte/line counts, truncation offsets, and an incomplete flag. Only a stream
that outgrew its preview has an artifact (`reference` and `sha256`); a stream
the result output holds whole has neither, and `retained_output.reference`
(the single stream's artifact or the generic manifest) is absent when no
stream needed one. Failed/cancelled calls retain accepted output
with their terminal status and error. Self-paginating tools omit output retention
and fail instead when a requested page exceeds the 2 MiB result bound.
`tool_output_elided` records which retained output compaction elided.

During cancellation cleanup, a progress record is considered retained once its
append command enters the session actor mailbox; actor FIFO then orders it before
the later terminal command even if persistence has not completed yet. Cleanup
deadline diagnostics count only display progress records that never entered that
mailbox; authoritative chunks already accepted into capture remain retained.

For a batch of tool calls from one model turn, `tool_call_started` events are
written in model content order before execution begins. Calls may then execute
in parallel, so progress and `tool_call_terminated` events from different calls
may interleave, and terminations commit in completion order. The ordering
guarantee is per call: its start precedes all of its progress events,
which precede its single termination. Consumers must correlate calls by
`tool_call_id` rather than cross-call event position. A failed termination
carries one of the [tool failure codes](tools.md#tool-call-failures).

`internal_agent_usage_recorded` attributes each completed
internal model request to its internal run, internal agent ID, kind, and resolved
model. It carries the same optional `estimated_cost_pico_usd` stamp. The same
session, agent, and global projections include these records.

`skill_loaded` and `skill_invocation_noted` persist skill use. `skill_loaded`
stores the rendered body, skill name, source path, arguments, base directory,
and at most ten supporting-file paths. It is pinned across context checkpoints.
An identical repeat uses the shorter `skill_invocation_noted` payload.

`user_input_admitted` normally belongs to an active run. A steer accepted for a
queued delegated child is runless and requires that the session have no active
run. It is persisted immediately and enters the next run's pending-input FIFO,
including when a terminal child is queued for resume. A queued cancellation
appends a runless `user_input_recalled` naming each such admission so those
inputs cannot leak into a later resume. Promotion appends the ordinary run-owned
`user_input_submitted` event, so transcript rendering and model history use the
same path as interactive run steering.

`user_input_submitted` and `user_input_admitted` carry `client_input_id`
(since client protocol 4.2.0) when a client submitted the input: the
`client_run_id` of its `session.submit_input`, so the client matches the
message it shows as sending to its record. Input no client submitted, input
promoted from a steer or carried over a restart, and older logs carry none.

Every input-lane event stores its input as `content: UserContent`, a nonempty
list of parts tagged by `type`: `text { text }` or
`file { artifact: { sha256, byte_length, media_type, filename? } }`. That covers
`user_input_admitted`, `user_input_submitted`, `user_input_recalled`, and
`user_input_queued`. Model history sends text parts as they are and file parts
as files read from the session tree's artifact store, the way tool-emitted user
messages carry theirs; a missing or damaged artifact becomes a short note. A
part of a kind this build does not know is kept and never sent to a model.
The content is what the client submitted (`run.start`,
`session.submit_input`), after any `user_before_input` transform. A writer
rejects a file part whose artifact reference is malformed. The artifact a file
part names stays in the tree's store for as long as an event references it,
like a tool attachment: revert sweeps and fork linking count it.

`message_injected` is a run-owned role and `content` message accepted from `agent_before_start`. It is
written during run setup and projected into model history, so reopen, fork, revert, and compaction
use the injected message without consulting the plugin again. Its `content`, like a
`producer_message_accepted` `body`, has text parts only. `user_input_transformed` is the
run-owned audit record written immediately before `user_input_submitted` when `user_before_input`
changes direct input; it contains both `original_content` and the non-blank committed `content`.

Running-resume rollback and `session.recall_input` append
`user_input_recalled` with the exact `user_input_seq` of its admission (in the
same run, or runless for a runless admission). Replay removes that specific
pending input and preserves the others.

`session_model_selected` (`selection`) is the session-level model pick a client
made with `session.select_model`; it is runless and its origin names the client.
Later runs that name no selection of their own use it. Format 9 writes it no
more: the pick is the session's `settings.json` `model`, which clients read
from `SessionMeta.settings`.


### Prompt blocks

[The frozen context](system-prompt.md#the-frozen-context):

- `prompt_blocks_recorded` (format 8 and older; format 9 writes the blocks
  in `system_prompt_composed`) comes before a run's first request, unless the
  run is an ACP agent's or a plugin replaced its prompt. `blocks` lists `key`
  (`runtimes`, `tool_instructions`, or `skills`), `start`, and `len`, in
  bytes of the run's `composed_prompt`; `composed_live` says whether the run
  composed them rather than copying the previous run's.
- `context_refreshed { reason, changed }` comes
  after a refresh run's `run_started`, before its first request, and
  starts a new tool round. `reason` is `engine_updated`, `tools_changed`,
  or `agent_changed`, an open enum read as `unknown`; `changed` holds
  `system_prompt`, `agent_md`, and `memory` flags and `tools` (`added`,
  `removed`, `changed`, by name). Skills loaded before it sit with the turns
  before the conversation, and in-place `agent_md_loaded` and
  `memory_loaded` before it are left out of history.
- `agent_md_loaded` and `memory_loaded` have an optional `in_place` (1.62.0):
  a runtime a client attached since the previous run, recorded at the next
  run's start and rendered where it was recorded; the turns before the
  conversation stay as they were. An in-place `memory_loaded` holds only the
  new machines.
- `tool_round_started` has an optional `engine_build` (1.62.0): the release
  tag, or commit, of the engine that started the round.
- `prompt_blocks_announced` carries `blocks`, each a `key` and its new
  `text`, or no `text` when the block no longer applies. Model history renders
  it in place as a user turn; a checkpoint leaves earlier ones out of the
  messages it keeps, and the next request announces afresh.
- `system_prompt_composed { composed_prompt, prompt_fingerprint, blocks? }`
  records a system prompt a run composed that differs from the one in
  force: in format 9 at a run's admission when the run composes its prompt
  (the session's first run, a change of agent or preset, an eager tool
  change), before its first request; and right after a native run's
  `context_checkpoint_committed` when the checkpoint composed the prompt
  afresh. A run that composes a prompt equal to the one in force writes
  nothing. Every later request carries it, until a later one; the rest of the
  run's setup (permissions, models, limits) stays as the run started. The
  prompt in force is the latest of this record and, in a log of format 8 or
  older, of the latest `run_started` that carries `agent`, whatever run
  wrote it (client protocol 6.0.0); a revert that cuts it leaves the earlier
  one in force. `blocks` is as for `prompt_blocks_recorded`, absent when a
  plugin replaced the prompt. Clients show it in the system prompt row.

They are audit events: an engine that does not know them composes every
prompt afresh.
### The queued-input lane

The queued-input lane is session-level, so its events are runless.
`user_input_queued` holds an input waiting for the running run to complete, with
the `selection` and `client_run_id` of the run it will start; its origin is the
client that queued it. The entry leaves the queue when a `run_started` carries
its `client_run_id`, when `user_input_queue_recalled` names its `queued_seq`, or
when every entry is voided by a `run_finished` that did not complete,
or by `user_input_queue_voided` (written when a queued input cannot start). A
voided entry goes back to the client that queued it.

## Compaction checkpoints

`context_checkpoint_committed` carries a `commit` containing the text summary or
opaque native checkpoint, `boundaries`, and `budgets`. Internal summaries cover
the active pre-compaction history before the recent messages retained unchanged
after the summary; the two do not overlap. Active history is the currently assembled context,
not a reload of events replaced by earlier checkpoints. The original saved log
is preserved; retained recent messages are replayed from it. System and tool
context comes first, followed by the `AGENTS.md` turn, the memory turn, the
summary, and the recent messages. A checkpoint with `memory_in_summary` leaves
memory to its summary: there is a memory turn only when a `memory_loaded` was
recorded after it. A checkpoint with `context_fresh` records its
`AGENTS.md`, and without `memory_in_summary` its memory, again just before
itself, and pins nothing older; one without it, in an older log, pins the
latest `AGENTS.md`,
the latest memory snapshot, and every skill loaded before it, which then sit
between the memory turn and the summary. See [Compaction](../sessions/compaction.md) for selection
and fit rules.

The retention fields:

| Field within `commit` | Type | Meaning |
|---|---|---|
| `boundaries.recent_from_seq` | `u64` or `null` | Inclusive starting sequence of the retained original-message suffix. `null` means no retained suffix. |
| `budgets.keep_recent_tokens` | `u64` | Effective recent-history token budget for this checkpoint, not the raw configured request or a count of retained tokens. |
| `checkpoint.native` | object, optional | On an `internal_summary` checkpoint, the provider window compacted from the same events (`window`) and the last event it covers (`source_through_seq`). Absent when native compaction was not attempted or failed. |
| `reason` | object, optional | Why the checkpoint was made, when not for size, overflow, or a manual request: `{"type": "cache_expiry", "expires_at", "next_fire"?, "job_id"?}`, a compaction [before the prompt cache expired](../sessions/compaction.md#before-the-cache-expires), for the scheduled job `job_id` firing at `next_fire` when one decided it; or `{"type": "agent_switch", "from", "to", "summarized_by", "fallback"?}`, the summary of the whole session, keeping no recent messages, that the ACP agent `to` starts from after the turns of `from` ([switching agents](../extend/acp-agents.md#switching-agents)), written by cookie's compaction agent (`summarized_by: "native"`) or by the outgoing ACP agent in a fork of its conversation (`"agent"`); `fallback` says why the outgoing ACP agent did not write it (`no_coverage`, `unreachable`, `no_fork`, or `no_answer`). A reader treats a type it does not know as no reason. |
| `context_fresh` | bool, optional | The context before the conversation was composed afresh for this checkpoint: `agent_md_loaded` and, without `memory_in_summary`, `memory_loaded` recorded just before it hold what the model reads, and a skill loaded before the kept range is not carried. Absent, or `false`, in older checkpoints. |
| `memory_in_summary` | bool, optional | The summary carries the memory the model read: the checkpoint recorded no `memory_loaded`, and none recorded before it reaches the model after it (client protocol 4.7.0, [memory spec](../specs/memory.md) section 7.3). Absent, or `false`, in older checkpoints, whose summaries left memory out and which keep the latest snapshot before the conversation. |
| `checkpoint.folded_tools` | string array, optional | On an `internal_summary` checkpoint, the [deferred tools](#deferred-tools) loaded before it, and the previous checkpoint's: the next tool round declares them up front. Absent when empty; at most 1,024 names. |

The effective budget is at most `min(configured keep_recent_tokens,
input_budget / 4)` and is further limited by actual post-checkpoint available
space. Complete tool-call/result groups can leave the retained suffix smaller
than that budget; an oversized newest indivisible group yields no tail rather
than exceeding the budget. A reader never infers a suffix from current
configuration.

A request on the window's provider and model uses the window, with no
independently appended recent-message suffix; every other request uses the
summary and its recent messages. The `native_window` checkpoint, a window
without a summary, is read but no longer written. Neither checkpoint path
rereads files.

## Subscriptions

`event.subscribe` returns retained events after the optional cursor and
starts `event.subscription` notifications. With `limit`, it returns at most
that many events; when more remain it sets `has_more: true` and starts no
notifications, and the client asks again with the last returned `seq` as the
cursor. Only the final page (no `has_more`) subscribes, atomically with its
snapshot, so events appended between pages arrive in a later page and none are
missed. Without `limit` the first response is the final page. Paging a session
this process does not own parses its log once and serves later pages from
memory while the file is unchanged.

### Newest first

A client can open a session at its newest messages instead of
replaying it from the start ([session storage
spec](../specs/session-storage-v3.md)).

`view: "display"` asks for the display view, what a transcript shows of
the events: `model_request_prepared` and a `model_replay_evaluated` that
discards nothing are left out; in a page, a `model_tools_published`, an
`acp_session_updated` command list or starting options, or an ACP tool
presentation that a later event of the page replaces is left out (an
update left with nothing goes); a tool result's `metadata`, which no
transcript reads, is `null`; and a tool result whose output, display, and
metadata take more than 4 KiB is cut: its `output` keeps its first 2 KiB
and its `display` fits 2 KiB with the usual `omitted_*` counts. The result's `cut` lists each cut result's `seq` and
the whole result's `bytes`; `event.read` returns the stored event. A
forward page in the display view always ends with the last event it covers,
so the next page and the live tail follow on from it. The
first page (no `cursor`) of a `limit`ed request that has more holds
`view_events`, how many events its view holds in all: the web client reads
a session's whole display view page by page and counts its progress
against it. Live notifications are sent whole in either view.

`from: "tail"` takes no cursor or limit. The answer holds the newest
events within `max_bytes` (256 KiB unless given, at most 1 MiB, measured
before compression), starting at a `run_started` or `user_input_submitted`,
and goes live like a final page. Its `window` holds:

- `header`: the events before the answer's first that the session's
  current state depends on, in sequence order: the session's creation, the
  latest run and its end, memory, published tools, ACP session and its
  latest commands, options, starting options, and context use (an
  `acp_session_updated` there holds only those), model selection, goal and
  its changes, runtime attachments still attached, a hold, tools announced
  since the latest compaction, and inputs still queued. A client folds them
  before the events, so its state ends where a full replay's would;
- `older_cursor`: the sequence of the answer's first event, which
  `event.page` takes as `before`, or `null` when the answer starts at the
  beginning of the log;
- `gap`, when the newest run alone is larger than the budget: the answer
  then holds the run's start through its first input, a gap, and the run's
  newest model attempts. `after_seq` and `before_seq` are the events on
  either side, and `skipped` how many display events between them it left
  out. It still holds those between them the state depends on: the
  settings above, an approval or question not answered, an input admitted
  but not applied, and a tool call still running.

Resume or tail (since client protocol 4.8.0): a request with a `cursor` and
`max_bytes`, and no `from` or `limit`, asks for the events after the cursor
if they fit in `max_bytes`, measured as the tail's budget is (the events'
size in the request's `view`, before compression), and otherwise for the
tail: the answer is then exactly that of `from: "tail"`, with its `window`
and the live tail, and the client replaces what it holds with it instead of
continuing it. A client that kept a copy of a session while it was away reads
at most one window to catch up, however long it was away. The answer to a
cursor whose `cursor_timestamp` no longer matches is still `stale_cursor`,
whichever way it would have gone. A client sends these members only to a
daemon of 4.8.0 or later; an older daemon ignores `max_bytes` without
`from` and pages the events after the cursor.

`events.page { session_id, before, view, max_bytes, header }` returns the
newest events before `before` within the budget, starting at a run or a
model attempt when one fits and holding at least one event while any
precede `before`, with the `header` and `older_cursor` for its first event.
It reads the session's own log, registers no tail, and loads no subagent. A
client that holds a gap reads into it with its `before_seq`, and older
history with its `older_cursor`; it folds again everything it holds when a
page arrives.

`header` says which header the page carries: `full` (the
default) the whole of it; `none` none, for a page read into a gap; and
`delta`, for a client that holds the header of what starts at `before`
(older history read with its `older_cursor`), only the events of the new
header it lacks or holds differently. The client keeps the events of its
header before the page's `older_cursor` that the answer holds no event of
the same sequence for, and adds the answer's: every other event of the
newer header is the same in the older one. A new header comes whole when
the page starts at the log's beginning (`older_cursor` `null`): it is
empty.

The display view sends a tool result's
display text that repeats its `output` once: the text of a `text`,
`markdown`, or `code` block or of a `terminal` segment, or the `lines` of a
`file_excerpt`, is empty in the event, and the answer's `spans` lists
`{seq, block, segment, start, end}` for it: `output[start..end]`, in bytes,
is the text, and for a `file_excerpt` its lines, one per line, each after
its line number and `": "`. `segment` is present for a `terminal` block.
Live events and `event.read` are sent whole.

The answer that registers the live tail, a final page or a
`from: "tail"` answer for a session the daemon owns, says `live: true`. A
client that subscribes a session before `session.resume` has answered (to
show it at once) knows from it whether it already follows the tail or has
a snapshot to subscribe again once the session is its own.

`event.unsubscribe` ends the connection's live tail for a session: no further
`event.subscription` or `event.plugin` notification for it is sent, and the
shared client drops messages already in flight and stops recovering it until it
subscribes again. A session no connection has a tail on can be evicted from the
daemon's memory, so a long-lived client releases sessions it no longer shows.
The TUI keeps the sessions of its eight most recently viewed trees subscribed,
so switching back is instant, and releases the others once they have no run and
no pending or queued input; it keeps their last state and catches up from it
when one is reopened.

A connection holds at most one live tail per session. Subscribing a session
the connection already follows (reopening it, or a recovery replay) replaces
its tail in the same step as the new snapshot: notifications the old tail had
already queued are written first, then the new tail's, and nothing reaches
both. Durable events carry a `seq` a client can drop a copy by, but transient
output does not, so two tails would show every streamed delta twice.

A notification is tagged as a stored event:

```json
{ "type": "event", "event": { "engine_version": "0.1.0", "seq": 43 } }
```

live-only stream output, which has no sequence of its own:

```json
{
  "type": "transient",
  "event": {
    "session_id": "...",
    "run_id": "...",
    "after_seq": 43,
    "timestamp": "...",
    "payload": { "type": "text_delta", "attempt_id": "...", "text": "..." }
  }
}
```

or a gap indicating that the subscriber must rebuild its disposable projection:

```json
{
  "type": "gap",
  "session_id": "...",
  "last_delivered_seq": 42
}
```

Stored sequences stay gap-free across a streamed turn, so replay cursors only
ever point at durable events. A transient event belongs right after the durable
event `after_seq`: it never advances the cursor, is never stored, and is
never a reason to recover. A subscriber that starts from the beginning (no
cursor, or `0`) first receives the output streaming at that moment, coalesced
into `transient` messages after the durable tip; one resuming from a cursor
does not, since it may already hold part of it, except an ACP agent's live
state (`acp_live_update`), whose values are whole. The shared client delivers one only when its
`after_seq` equals the subscription cursor, including output buffered while a
replay is in flight; anything else is stale or outruns a durable event the view
has not seen, and is dropped. The engine drops transient output for a
subscriber whose queue is nearly full rather than spending the slot reserved
for a gap.

A revert cuts the log and the next appends reuse the removed sequence
numbers, so live subscribers receive a rewind:

```json
{ "type": "rewound", "session_id": "...", "through_seq": 41 }
```

A subscriber drops everything it holds past `through_seq`; later events follow
on from it. The shared client also replays the session in full. A reader that
was not subscribed when the cut happened cannot tell a reused sequence from the
event it replaced, so a replay request may carry `cursor_timestamp`, the
timestamp of the event at `cursor` as the reader saw it. When the session's
event at `cursor` has a different timestamp (or no longer exists), the response
is `{ "events": [], "stale_cursor": true }`, no tail is registered, and the
reader must replay from the start. The shared client sends it on every
recovery replay.

Tool stdout and stderr use separate snapshot, delta, and gap notifications.
Offsets are byte offsets, and clients use a snapshot after a gap before applying
later deltas. The ordinary event subscription also includes live-only
`tool_call_progress` output chunks and the durable terminal events without a
separate filter.
