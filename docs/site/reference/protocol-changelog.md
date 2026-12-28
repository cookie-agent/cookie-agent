# Client Protocol Changelog

The client protocol's version is `MAJOR.MINOR.PATCH`
(`cookie_agent_protocol::CLIENT_PROTOCOL_VERSION`). From 1.0.0 a minor only
adds and a major breaks; before it, every minor could break the wire (see the
[compatibility spec](../specs/compatibility-v1.md)).

## 6.3.0

- `address.check { url, listen? }`: the daemon opens `url` itself and says
  whether it reached this daemon: `outcome` (`reached`, `no_answer`,
  `other`, or `cannot_listen`; open to later values) and the HTTP `status`
  of what answered. With `listen`, it serves the public paths there while
  the check runs, so a tunnel can be tested before `[public] listen` is
  saved ([onboarding's address](../specs/onboarding-address.md)). Guests
  cannot call it.

## 6.2.0

Plugin protocol 5.2.0 carries the same event change.

- `ApprovalRequest` gains the optional `agent_reason`: why an ACP agent's
  harness asks, in its words, at most 1000 characters. It comes from the
  `description` of the agent's `session/request_permission`.

## 6.1.0

Plugin protocol 5.1.0 carries the same event.

- `history_format_raised { history_format }`: a log whose
  `session_created` names an older history format reads as
  `history_format` from this record on. It is appended once, when a build
  of that format first opens the log for writing
  ([session settings](../specs/session-setup.md)). The records before it
  keep their older format. Clients need not show it.

## 6.0.0

Breaking: peers of major 5 and major 6 do not connect, so a client older than
the daemon must be updated with it. Plugin protocol 5.0.0 carries the same
event changes.

A session's setup is no longer frozen into its log: a run's agent, prompt,
and models are resolved from its `selection` against the agent's current
definition, and its settings travel in its metadata
([session settings](../specs/session-setup.md)). History format 9 stops
writing the optional members below, so readers must not need them.

- `run_started.agent` and `run_started.internal_agents` become optional,
  written only by history format 8 and older. Attribute a run to
  `selection.agent`.
- `session_created.creation_agent` becomes optional (format 8 and older),
  and gains `delegation_ceiling` (the depth ceiling a delegated session was
  created under) and `inherited_models` (the parent's models a child whose
  agent names none inherited).
- `delegation_reserved.child_agent` becomes optional (format 8 and older),
  and gains `selection` (the child's run selection) and `inherited_models`;
  `cache_strategies` may be empty, and without `child_agent` has one entry
  per inherited model.
- A `system_prompt_composed` stays in force until the next one, whatever
  run wrote it: the prompt in force is the latest of it and of the latest
  `run_started.agent`'s `composed_prompt`. Format 9 also writes it at a
  run's admission when the run composes a prompt that differs from the one
  in force, and no longer writes `prompt_blocks_recorded`.
- `SessionMeta.settings`: what the session's next run starts from, its
  `model` (`selection`, `choice`, `settled_fallback`), `tool_exposure`, and,
  for a root, `permission_mode` (the tree's, `auto_approve` when it recorded
  none). Read the session's model and tool choices from it rather than by
  folding `session_model_selected` and `session_tool_exposure_set`.
- `HeldReason` gains `agent_missing { agent }`: the session's agent no longer
  exists, and its input waits until another agent is picked (a root) or the
  agent comes back. Only `SessionMeta.held` reports it; no event records it.
- Format 9 no longer writes `session_model_selected`, `permission_mode_set`,
  `session_permission_overlay_set`, `session_permission_suggestions_set`,
  `session_tool_exposure_set`, or `tree_approval_grant_committed`; their
  types stay for older logs.

## 5.3.0

- [Daemon updates](protocol.md#daemon-updates): `update.status` reads the
  current offer and install state, `update.install` installs the offered tag,
  and `update.changed` asks owner clients to read the status again.

## 5.2.0

- New state event `image_limit_learned { attempt_id, resolved_model,
  max_count?, max_bytes? }`: a model refused an attempt for the images it
  carried, and later requests to the same provider model remove their
  oldest images to stay within the limit learned. Clients show nothing for
  it ([image limits](../specs/image-limits.md)).
- `native_replay_cut`'s `cause` adds `media_trimmed`: the request's prefix
  changed only by the images the engine removed. Older clients read it as
  `unknown`.
- A model's image `max_count` and `max_bytes` are now the provider's
  documented limits (Anthropic 600 images, or 100 on a 200k-token model)
  instead of 20 images and 20 MB for every provider.
- Plugin protocol 4.7.0 carries the same event additions.

## 5.1.0

- `native_replay_cut` adds `dropped`: for a `provider_dropped` cut, each
  replayed reasoning block the provider said it dropped, as
  `{path, reason}` in the provider's terms (Anthropic's
  `input_transformations`: `prefix_binding_mismatch`,
  `model_binding_mismatch`, or a reason added later), at most 16. The
  clients show the reasons in the cut's row. Empty for any other cause and
  in older logs. Plugin protocol 4.6.0 carries the same event addition.

## 5.0.0

Breaking: peers of major 4 and major 5 do not connect, so a client older than
the daemon must be updated with it.

- `CronTemplate.model` and `WebhookTemplate.model`, the model of a
  new-session job's or webhook's sessions, change from a model selection
  (`{"model": "<key>", "variant": "<id>"}`) to one field the user and agents
  both write: `{"model": "<model>", "effort": <0-100>}`, each member
  optional. `model` is a model key, `default_model`, `small_model`,
  `utility_model`, or an ACP agent's own model value, and is resolved at every
  fire or request; `effort` is an integer from 0 to 100 laid over each model's
  own levels, and `variant` is gone ([delegate_subagent's model and
  effort](../specs/delegate-model-effort.md) section 8). The daemon stores both
  in `crons.json` and `webhooks.json` version 3 and refuses an older
  file. The event log carries no
  template, so events and the plugin protocol are unchanged.

## 4.12.0

- `AcpSessionMessage` adds `peer_session`, the cookie session of the peer
  when it is one of the agent's own subagents. A message the agent received
  from it, during a turn, shows as the subagent's report, linked to it, as a
  native subagent's report and a report to an idle session do. Absent for
  the parent, any other peer, and in older sessions. Plugin protocol 4.5.0
  carries the same event addition.

## 4.11.0

- `DelegateRequestPayload`, in a delegation's recorded request, adds `model`
  and `effort`: what the `delegate_subagent` call wrote, each written only
  when it gave one and absent in older logs ([the delegate tool](tools.md#delegate_subagent)).
  Plugin protocol 4.4.0 carries the same event addition.

## 4.10.0

- The `acp_agent` producer owner adds `sender`, the agent's own subagent
  session whose message started the work, when one did. Clients link the
  message's label (`from subagent <name>`) to it. Absent when the parent or
  no message started the work, and in older sessions. Plugin protocol 4.3.0
  carries the same event addition.

## 4.9.0

- `ServerHello` adds `web_build`: the build stamp of the web page the daemon
  serves, absent when it serves none and from guests. A page compares it
  with its own stamp and reloads once when they differ
  ([offline web app](../specs/offline-web-app.md) section 3.2).

## 4.8.0

- `ServerHello` adds `store_id`, a random id the daemon keeps in its data
  root: stable across restarts, new for a data root started afresh. Clients
  that keep a copy of the daemon's data key it by the daemon's address and
  this id. Absent from older daemons and from guests.
- `event.subscribe` with a `cursor` and `max_bytes` and no `from` reads on
  from the cursor when the events after it fit `max_bytes`, and otherwise
  answers as `from: "tail"` does, with its `window` and live tail (resume or
  tail, [events](events.md#newest-first)). `max_bytes` with a `cursor` takes
  no `limit`. A `stale_cursor` still answers `stale_cursor`.

## 4.7.0

- `ContextCheckpointCommit` adds `memory_in_summary`, written only when
  set: the checkpoint's summary carries the memory the model read, it
  recorded no `memory_loaded`, and no snapshot recorded before it reaches
  the model after it ([memory spec](../specs/memory.md) section 7.3).
  Checkpoints without it keep the latest snapshot before the conversation.
  Plugin protocol 4.2.0 carries the same event addition.

## 4.6.0

- `session.archive` archives a root session with its whole tree, and
  `session.unarchive` brings back the archive that holds a session
  ([very large sessions](../specs/large-sessions.md)). Archiving
  is refused with `session_tree_active` while anything in the tree is
  running, waiting, queued or has background work; a subagent cannot be
  archived alone.
- `session.list` adds `archived`: `true` lists the archived roots instead of
  the others.
- `session.get` answers an archived session with `archived`: the head of the
  archive that holds it and its final result, what its Archived page shows.
- Reading or changing an archived session's history is refused with
  `session_archived`.

## 4.5.0

- `SessionMeta` adds `archived_at`: when the session was archived, packed
  away with everything it delegated
  ([very large sessions](../specs/large-sessions.md)). An archived
  session's events cannot be read until it is unarchived; clients show its
  Archived page instead of the transcript.

## 4.4.0

- `runtime.list`'s `RuntimeListing` adds `connection_history` for a dial-in
  runtime: how often it connected and was refused since the daemon started,
  and its latest refusal or dropped connection with when
  ([runtime connection history](../specs/runtime-connection-history.md)).
  Clients show it once the runtime reconnected or was refused.

## 4.3.0

- The `handshake` reply adds `server_time`, the daemon's clock when it
  answered, so a client whose clock is off shows times by the daemon's
  ([Server clock](../specs/server-clock.md)).

## 4.2.0

- [Send feedback](../specs/send-feedback.md): `session.submit_input`'s
  `client_run_id` is the input's idempotency key in every mode. A repeat
  with the same key answers with what the first submission did (the run it
  started, the steer it was admitted as, or the queue entry it made) and
  never runs the input twice. `user_input_submitted` and
  `user_input_admitted` carry it as `client_input_id`, so a client matches
  the message it shows as sending to its record.
- The live-only `run_preparing` event (`client_run_id`, open `stage`) says
  what a requested run's start waits on when a step takes more than a
  moment: the session, a runtime starting, MCP servers, plugins, or reading
  AGENTS.md. Plugin protocol 4.1.0 carries the same event additions.

## 4.1.0

- `session.usage` with `tree` adds `storage_bytes`: the bytes the files of
  the sessions its rollup adds up take on disk
  ([very large sessions](../specs/large-sessions.md)).

## 4.0.0

- [Goal requirements](../specs/goal-requirements.md) replace `GoalState.items`
  with `requirements` and boolean `finished` with requirement statuses.
  The goal projection adds event-derived timestamps, a `blocked` status, and
  an optional completion or blocker reason. Lifecycle events can carry a
  requirements replacement atomically. Goal activation carries initial
  requirements and whether the agent already introduced the goal.
- The goal event changes also require plugin protocol 4.0.0. Runtime
  protocol 1.24.0 is unchanged. Older session logs convert to history format 7
  without inventing evidence for past completions.

## 3.7.0

- [`catalog.refresh`](protocol.md#refreshing-the-catalog) lets owner clients
  check models.dev and ChatGPT for updated model data. The reply contains
  only per-source outcomes; catalog views still arrive via `catalog.get`
  and `catalog.changed`.

## 3.6.0

- [`workspace.usage`](protocol.md#workspace-usage) takes a required `days`
  (1 through 30, including today in UTC) and returns daemon-wide usage
  rows by day, project, agent, and model, plus collection and snapshot
  status. Guests cannot call it. `DaemonStatus.workspace_usage` advertises
  availability and defaults to `false` when absent.

## 3.5.0

- Adds the run-scoped `scoped_agent_md_loaded` event to the client and plugin
  streams (plugin protocol 3.4.0). It anchors a workspace instruction body or
  exact-content reference to a tool result. Native discovery emits it after
  a tool round; native history replays it at that round.

## 3.4.0

- `agent_md_loaded` identifies daemon-user instructions (`user: true`) and
  records the supplying machine and canonical path for workspace root
  instructions (`workspace: { machine, workspace }`). Historical events
  omit both fields and retain their rendering. The plugin stream carries
  these additive fields in 3.2.0. Runtime protocol 1.22.0 adds the opt-in
  root-only lookup to `runtime/context`.

## 3.3.0

- Session permission rules can carry `approval_agent` source and reviewer
  attribution (`approval_id` and `reason`).
- `session.permission.suggestions.set` changes a session's suggestion presets
  without granting access. `session.permission.get` returns those presets.
- Eligible requests include `constraints.suggested_session_rules`. An
  `approval.respond` with `approve_once` can also save a `session_rule` in the
  same durable decision. Existing responses and logs are unchanged. The plugin
  protocol is 3.1.0 for the additive event changes.

## 3.2.0

- `SessionMeta.last_incoming_message` gives the time of the latest input from
  the user or the session's direct parent agent, when known. The initial
  delegated task counts. Queued input counts when sent, not when taken by
  a run; replies, outgoing delegations, tool results, and autonomous wakes
  don't count. `sessions.changed` `upserted` reports changes to this time.

## 3.1.0

- `SessionMeta.queue`: every input that came in for a session and was not
  sent to its model yet, in the order the model gets it, for every session
  state: the user's steered and queued messages and every waiting producer
  message, each a `QueueItem` with its `kind` (an open enum), `mode`,
  `title`, the `seq` or `message` that names it, who sent it, whether it can
  be taken back or dismissed, and `delayed_until` while a retry's backoff
  delays the run that takes it. `sessions.changed` `upserted` reports each
  change.
- `session.queue.read` `{ session, message }` → `read` with the waiting
  message's `title` and `content`, or `gone`.
- The restart notice's description says what the restart ended (`Daemon
  restarted · 2 background calls, 1 subagent ended`).

The events clients folded their pending strips from are unchanged; the
queue replaces that fold, and those clients keep working. See
[The queue](protocol.md#the-queue). The plugin protocol stays 3.0.0.

## 3.0.0

A major: clients and plugins of 2.x no longer connect, because events gain a
producer owner they cannot read. Every 3.x peer has everything 2.0 had.

- **Breaking:** `ProducerOwner` (the `producer_owner` of
  `producer_message_accepted`, `producer_message_discarded`, and
  `ProducerRegistration`) gains `restart {}`, the engine's restart notice,
  one per run a daemon restart cut off. `ProducerOwner` was a closed enum,
  so a 2.x reader fails on the whole event.
- **`ProducerOwner` is open from now on** (`x-open`): a kind a reader does
  not know reads as `ProducerOwner::Unknown`, so a new owner kind is a minor
  change. A known kind with a malformed body is still an error.
- `HeldReason::Restarted { how, background_calls, subagents }`
  (`type: "restarted"`; `how` is the open enum `crash`, `shutdown`, or
  `unknown`): a run a daemon restart ended holds its root session. Its
  resume keeps the failure count from before the restart.
- `session.queue.dismiss` `{ session, message }` → `{ dismissed }`:
  discards a waiting restart notice; any other message is refused.
- A run that ends `interrupted` with reason `daemon restart`, or
  `cancelled` by the origin `engine:shutdown`, no longer voids the queued
  inputs: `QueuedInputs` carries them, and the next run takes them all.
  `cookie_agent_protocol::restart_end` tells such an end apart.
- `session.list` lists a root whose entry says `running` with no live run
  as `interrupted`, held `restarted` with `how: "unknown"`.

See [Restart recovery](protocol.md#restart-recovery) and the
[spec](../specs/restart-recovery.md). The plugin protocol is 3.0.0
too, for the same events.

## 2.0.0

Clients of 1.x no longer connect.

- Removed `run.steer`; `session.submit_input` with `mode: "steer"`
  steers a running run.
- Removed `session.children` (`session.tree` lists a session's tree) and
  `session.producers`.
- `session.recall_input` no longer answers `not_owner`: any client recalls
  any waiting input.
- Removed `onboarding.preview` and its types, `onboarding.run`'s
  `install_kit` and `source`, its result's `written`, `skipped`, and
  `written_new`, the `onboarding_kit_unavailable` error, and the
  `small_model` onboarding requirement.
- Removed the `daemon.restarting` notification: a restart's wait is in the
  daemon's status (`daemon.status`), which every client reads. A starting
  daemon answers every handshake at once, with its status.
- History answers in the display view always send a tool result's display
  text that repeats its output as `spans`, `event.page` always takes
  `header`, and `session_created` keeps its history format on the wire.
- Every display block kind belongs to the first minor: no block reaches a
  2.x client downgraded to text.
- Cron jobs and webhooks take the tools' vocabulary
  ([tool naming spec](../specs/tool-naming.md)): `CronJob`,
  `Webhook`, and the `cron.*` and `webhook.*` create and update params
  name their display label `title` (was `name`) and their delivery `mode`
  (was `delivery`); a `CronTarget` or `WebhookTarget` into a root session
  is `{ root }` (was `{ session }`), and the target kind, the resource of
  the `cron` and `webhook` permissions, is `root` (was `session`).
- One title cap, `TITLE_MAX_CHARS`, of 96 characters: cron job and webhook
  titles (were 80), new-session template titles, asset titles and forward
  titles (were 200), and `<attach title>` (was 200). Writers hold to it;
  longer titles already stored still read.
- One name per concept in client params
  ([tool naming spec](../specs/tool-naming.md)): a param
  naming a session is `session` (was `session_id`; `approval.list`'s
  `root_session_id` too), several are `sessions` (was `session_ids`, in
  `session.unread.set` and `session.pin.set`), and one naming a runtime is
  `runtime` (was `runtime_id`), in `RuntimeAttachRequest`, a guest's hello,
  and `content.urls`' artifact targets as well. Params that named a cron
  job, webhook, agent, share, or push subscription by a bare `id` name it
  `cron`, `webhook`, `agent`, `share`, or `notification`.
  `session.submit_input` takes `mode` (was `delivery`), and
  `session.fork` and `cron.run` answer the new session as `session`, as
  `session.usage` and a `SessionShare` name theirs. Event payloads, and
  records' own IDs (`SessionMeta.session_id`, `CronJob.id`, …), keep their
  names.
- One method namespace per noun, singular: `agent.*`, `asset.*`, `cron.*`,
  `event.*` (`event.page`, `event.subscribe`, `event.unsubscribe`,
  `event.subscription`, `event.plugin`), `file.*`, `forward.*`,
  `machine.*`, `notification.*`, `plugin.*`, `project.*`, `runtime.*`
  (`runtime.agent.*` was `runtimes.agents.*`), `session.*`
  (`session.changed`, `session.runtime.list`), `share.*`, `skill.*`, and
  `webhook.*` (were `agents.*`, `assets.*`, `crons.*`, …). The model
  catalog's `runtime.snapshot.get` and `runtime.changed` are
  `catalog.get` and `catalog.changed`, leaving `runtime.changed` to the
  runtimes (was `runtimes.changed`).
- Verbs name what a method does: `mcp.server.add`, `edit`, and `remove`
  are `mcp.server.create`, `update`, and `delete`; `files.remove`,
  `machines.forget`, `machines.forget_runtime`,
  `runtimes.agents.remove`, and `session.background.forget` are
  `file.delete`, `machine.delete`, `machine.runtime.delete`,
  `runtime.agent.delete`, and `session.background.delete`;
  `session.set_permission_mode` is `session.permission.set_mode`;
  `files.ops` is `file.op.list`. `get` names a thing's metadata and `read`
  its content: `skills.get` is `skill.read`, `config.get` `config.read`.
- Merged methods: `session.tree_usage` is `session.usage` with
  `tree: true`, answering `session_count`. `session_share.create` and
  `forward_share.create` are `share.create` with a `target` (`asset`,
  `session`, or `forward`), and `session_share.update` is `share.update`,
  which refuses a member the link's kind does not have; both answer the
  `share` tagged by its kind. `onboarding.run` and the onboarding status
  take and report each model field as one list, `default_model`,
  `small_model`, and `utility_model` (the `*_list` members and the single
  first model a field reaches are gone).
- Share expiry is `expires_in_hours` (0 or less: never) in `share.create`
  and `share.update`, counted from the call; `ShareExpiry` is gone.
- The hello's unused `features` is gone from `ClientHello` and
  `ServerHello`, and `ServerHello.machine_id` is `machine`.
- Cron job IDs carry `cron_` and webhook IDs `wh_`
  ([tool naming spec](../specs/tool-naming.md)):
  `CronJobId` is `cron_` and eight lowercase letters and digits, `WebhookId`
  `wh_` and eight, everywhere a client meets them: `CronJob.id`,
  `Webhook.id`, the `cron` and `webhook` params, `SessionCron.job_id`,
  `SessionWebhook.webhook_id`, a `cache_expiry` checkpoint's and a planned
  cache compaction's `job_id`, and a thread prompt's origin
  (`engine:cron-cron_…`, `engine:webhook-wh_…`). Nothing accepts the bare
  form; a bare ID is refused with an error that names the prefix. An event
  origin's slug may hold `_`. Stored sessions are converted
  ([history format 5](events.md#history-formats)). Plugin protocol 2.0.0
  carries the same events.

## 1.119.0

- [Subagent counts](protocol.md#subagent-counts): a root session's
  `SessionMeta` gains `subagents` and `running_subagents`, how many
  subagents its tree holds and how many of them run, so a session list can
  offer and show any root's tree without reading it first.

## 1.118.0

- [Silent replies](../specs/silent-replies.md): `run_finished`'s
  `completed` outcome gains `silent`, set when the run's final text is a
  silent reply (`<no_reply/>`, `<no_reply>note</no_reply>`, or text ending
  in a `<no_reply/>` line), which notifies no one. Plugin protocol 1.55.0
  carries it.

## 1.117.0

- [Switching agents](../specs/agent-switch-handoff.md): a checkpoint's
  `reason` may be `{"type": "agent_switch", "from", "to", "summarized_by",
  "fallback"?}`, the summary of the session an ACP agent starts from after
  another agent's turns (`summarized_by`: `native` or `agent`; `fallback`:
  why the outgoing ACP agent did not write it), and `acp_session_started`'s
  record gains `seeded_by_checkpoint`, the checkpoint whose summary its first
  prompt carried. Plugin protocol 1.54.0 carries both.

## 1.116.0

- [Tools on demand](../specs/acp-tools-on-demand.md): an ACP agent
  declaration (`runtimes.agents.set` and listings, onboarding's inputs and
  presets) takes `tool_search`, `agent` or `cookie`, saying who searches the
  agent's tools; `deferred_tools_announced` gains `via_tool_call`, set where
  nothing loads the tools and `tool_call` runs them. Plugin protocol 1.53.0
  carries the event field.

## 1.115.0

- Copying, moving, and uploading a machine's files as operations that run
  in the daemon ([Files](protocol.md#files)): `files.copy`, `files.move`,
  `files.upload.begin`, `files.upload.chunk`, `files.upload.finish`,
  `files.op.resolve`, `files.op.cancel`, and `files.ops`; the
  `files.op.changed` notification; and the daemon's `PUT /m/up/…` route for
  an upload's bytes.

## 1.114.0

- Changing a machine's files ([Files](protocol.md#files)): `files.write`
  writes a whole file of at most 8 MiB, checking `expect` (the content it
  was read with, or that nothing is there) just before it is put in place;
  `files.rename` and `files.remove`; `files.read` takes `digest` for the
  whole file's `sha256`. A mismatch is the new `fs_conflict`. Runtime
  protocol 1.21.0 carries them.

## 1.113.0

- `files.save_asset` saves a file or folder of a machine as an asset of a
  session's tree, or of its project ([Files](protocol.md#files)); every
  `files.*` request takes an optional `session`, which reaches a runtime
  that runs one process per session tree in that tree's process, and the
  `/m/` route names such a process as `<runtime>~<session>`.

## 1.112.0

- Browsing a machine's files ([file browsing spec](../specs/file-browsing.md),
  [Files](protocol.md#files)): `files.list`, `files.read`, `files.urls`, and
  `files.mkdir`, for owner connections only; the daemon's `/m/` route, which
  serves a file of a machine live, with ranges, at a URL that `files.urls`
  makes and that expires; `browse` and `filesystem` on a machine's connected
  runtimes in `machines.list`; and the errors `files_unavailable`,
  `ambiguous_machine`, and `files_failed`. Runtime protocol 1.20.0 carries it.

## 1.111.0

- `session.background.forget`: the user takes an ACP agent's own background
  command (`agent_task`) off the list without stopping it, for one the agent
  will never report the end of. `AcpBackgroundEnded.dropped` (open:
  `forgotten`, `session_replaced`) records an end cookie decided rather than
  the agent: a forgotten command, or one whose agent session was replaced by
  a new or forked one. Plugin
  protocol 1.52.0 carries the new field.

## 1.110.0

- Web forwards ([forwards spec](../specs/forwards.md),
  [Forwards](protocol.md#forwards)): the daemon serves an `http` forward's
  app under `/p/<handle>/`, a guest's below its share; `forward_share.create`
  makes a public link to one, which `shares.list` lists in `forwards`; the
  attachment tag's `forward` source (`AttachSource.forward`, with `handle`
  and `path`) and the `forwarded` outcome with a `ForwardBlock`.
- `AttachSource` and `AttachmentOutcome` are open: a kind a newer daemon
  writes reads as unknown, which a client shows as an attachment it cannot
  show ([forwards spec](../specs/forwards.md)). Plugin protocol 1.51.0
  carries the change.

## 1.109.0

- Forwards ([spec](../specs/forwards.md), [Forwards](protocol.md#forwards)):
  `forwards.list`, `forward.create`, `forward.update`, and `forward.delete`,
  the `forwards.changed` notification, and the `forward` permission action.

## 1.108.0

- Files over HTTP ([folder artifacts spec](../specs/folder-artifacts.md), [Folders](protocol.md#folders)): `content.urls` gives, for up
  to 64 artifacts or assets, where the daemon serves each on its `/f/`
  route (a file's URL, or a folder's base and main file), or `null`.

## 1.107.0

- The attachment tag's `src` may name a folder, and `AttachSource.path`
  has an optional `main`, the folder's file to show it as
  ([folder artifacts spec](../specs/folder-artifacts.md)).
  Plugin protocol 1.50.0 carries it.

## 1.106.0

- The star card ([spec](../specs/github-star.md),
  [The star card](protocol.md#the-star-card)): `star.status`, whether the
  web page asks for a GitHub star and the account the daemon would star
  as, `star.answer`, the user's answer, and the `star.changed`
  notification.

## 1.105.0

- Attachments ([spec](../specs/attachment-handling.md)):
  `attachment.delivery`, what a message sent with a draft's selection would
  give its model of each draft file (`ending`, the `label`, and `reason`),
  and `artifact.thumbnail`, a thumbnail of an artifact of a session's tree,
  shaped as `asset.thumbnail`'s. Admission no longer refuses a file the
  model does not take (`media_unsupported`, `media_limit_exceeded`, and the
  model's `media_too_large` are no longer sent for an input): each request
  sends such a file as its label. Neither method exists on a 1.104.0
  daemon.

## 1.104.0

- Folders ([folder artifacts spec](../specs/folder-artifacts.md),
  [Folders](protocol.md#folders)): `folder` `{ main, files, bytes }` on
  `ArtifactRef`, `PersistedFilePart`, `Asset`, and `AssetBlock`; an optional
  `path` on `artifact.read` and `asset.read`; `artifact.manifest` and
  `asset.manifest`. Plugin protocol 1.49.0 and runtime protocol 1.18.0
  carry the new members.

## 1.103.0

- `agents.resolved` ([agent shortcuts spec](../specs/agent-shortcuts.md)): an agent document after every `inherit` and
  `{{default_prompt}}`, with its comments, its chain, where each key came
  from, the inherited prompt's lines, and the model variables it names,
  resolved.

## 1.102.0

- Temporary runtimes ([spec](../specs/temporary-runtimes.md)):
  `RuntimeListing.per_session`, true for a runtime whose template gives
  each session tree its own process (`scope = "session"`), and
  `RuntimeInstanceInfo.owner`, the root session whose process an instance
  runs on; `runtimes.disconnect` takes an optional `session` that stops only
  that tree's process (refused for a shared runtime and for
  `runtimes.connect`).

## 1.101.0

- `SessionMeta.needs_you` ([what waits for the user](protocol.md#what-waits-for-the-user)):
  `approval` and `question`, what waits for the user's answer in the
  session or any session below it, announced by `sessions.changed`
  `upserted` as it changes; live state.

## 1.100.0

- `ServerHello.default_permission_mode`: the mode a new session tree starts
  in when `session.create` names none, from `[approval] default_mode`.

## 1.99.0

- `SpeechStatus.recording` ([voice input spec](../specs/voice-input.md)): `wav` or `compressed`, how a client records for
  transcription, from `[speech] recording`.

## 1.98.0

- Voice input ([voice input spec](../specs/voice-input.md)):
  `speech.transcribe.begin`, `speech.transcribe.chunk`,
  `speech.transcribe.finish`, and `speech.transcribe.cancel`, a recording
  sent in chunks and transcribed by the daemon's `[speech]` backends, with
  `SpeechTranscribeBeginParams`, `SpeechTranscribeChunkParams`,
  `SpeechTranscribeFinishParams`, `SpeechTranscribeCancelParams`, and their
  results; `DaemonStatus.speech` (`SpeechStatus { max_seconds, max_bytes }`),
  present while voice input is on; the errors `speech_unavailable`,
  `speech_too_large`, `speech_unsupported_media`, `speech_failed`, and
  `speech_cancelled`. Share guests whose link lets them send may call the
  methods.

## 1.97.0

- Titles for the sessions webhooks and cron jobs start
  ([webhooks view spec](../specs/webhooks-view.md)):
  `WebhookTemplate.title` and `CronTemplate.title`, plain text given when
  the webhook or job is made, in place of its name in the sessions'
  titles; `title_auto` on both leaves each session untitled for the
  automatic title.

## 1.96.0

- Webhooks ([webhooks spec](../specs/webhooks.md)): `webhooks.list`,
  `webhooks.create`, `webhooks.update`, `webhooks.delete`,
  `webhooks.rotate`, `webhooks.secret`, `webhooks.event`, `webhooks.test`,
  and the `webhooks.changed` notification, with `Webhook`, `WebhookTarget`,
  `WebhookTemplate`, `WebhookValueSource`, `WebhookCondition`,
  `WebhookVerify`, `WebhookEvent`, and `WebhookCounts`; `WebhookId`;
  `SessionMeta.webhook` and `session_created.webhook` (`SessionWebhook`);
  `ThreadOwnerRef::Webhook`, whose thread prompts have the origin
  `engine:webhook-<webhook id>`; a webhook's events are producer messages
  of the source `webhook:<id>`; the errors `webhook_not_found`,
  `webhook_event_not_found`, `webhook_invalid`, and `webhook_store_failed`.
  Plugin protocol 1.48.0 carries the new members.

## 1.95.0

- Threads for new-session cron jobs ([webhooks spec](../specs/webhooks.md)): `CronTemplate` gains `thread_key`, a time format whose key
  routes each fire into one session per key, and `thread_prompt`, sent to
  each session the job creates as a plain user message, again after each
  compaction; `CronJob` gains `threads` (`CronThread { key, session_id,
  last_used }`), `CronFire` and `SessionCron` gain `thread_key`, and
  `delivery` is taken by a new-session job with a thread key. A thread
  prompt's `user_input_submitted` has the origin `engine:cron-<job id>`
  (`thread_prompt_origin`, `thread_prompt_owner`). Plugin protocol 1.47.0
  carries the new members.

## 1.94.0

- `AssetThumbnailResult` gains `retry_later` (false when absent): without a
  `thumbnail`, asking again later may give one, because the tool that draws
  it was missing or too slow, or the content went while it was read. When
  false, the content never has one, and a client may remember that by its
  `sha256` ([Asset thumbnails](../specs/asset-thumbnails.md)).

## 1.93.0

- `asset.thumbnail { store, asset }` returns `sha256`, the asset's current
  content, and `thumbnail?`, an `AssetThumbnail` (`media_type`, base64
  `data`, `width`, `height`): a JPEG, or a PNG for a picture with
  transparency, whose longer side is at most 768 pixels
  (`ASSET_THUMBNAIL_MAX_EDGE`). The daemon makes it of PNG, JPEG, GIF, and
  WebP pictures itself, of a video's first frame with `ffmpeg`, and of a
  PDF's first page with `pdftoppm`, each when it is on the daemon's `PATH`,
  and keeps it with the content. Other kinds have none
  ([Asset thumbnails](../specs/asset-thumbnails.md)). A guest of a
  conversation share may ask for the assets it may read.

## 1.92.0

- A new state event, `reviewer_turn_recorded { turn }`: a turn of the approval
  reviewer's conversation, with the `user` turn and the verdict as they were
  sent, in the reviewer's own log, a hidden child session filed in the reviewed
  session's folder ([Sessions that run forever](../specs/forever-sessions.md)). No session a client lists or reads holds it, so clients never
  receive it. Plugin protocol 1.46.0 carries it in the event schema.

## 1.91.0

- A new audit event, `system_prompt_composed { composed_prompt,
  prompt_fingerprint, blocks? }`: a checkpoint inside a run composed the run's
  system prompt afresh, and the run's requests carry it from there instead of
  its `run_started` agent's `composed_prompt`
  ([Sessions that run forever](../specs/forever-sessions.md)). The
  display view's header holds the latest run's latest one. Plugin protocol
  1.45.0 carries it in event notifications.

## 1.90.0

- `ContextCheckpointCommit` gains an optional `context_fresh`: the checkpoint
  recorded `AGENTS.md` and the memory snapshot again just before itself, and
  a native model's context pins nothing from before its kept range, loaded
  skills included ([Sessions that run forever](../specs/forever-sessions.md)). Plugin protocol 1.44.0 carries it in event notifications.

## 1.89.0

- `session.runtimes.list` (`SessionRuntimesListParams`, answered with a
  `RuntimesListResult`): the runtimes one session works on, without what describes
  the daemon beyond it, which a guest may read in place of `runtimes.list`
  ([The machine on a tool call](../specs/tool-call-machines.md)).

## 1.88.0

- Conversation shares ([spec](../specs/conversation-shares.md)):
  `session_share.create` and `session_share.update`
  (`SessionShareCreateParams`, `SessionShareUpdateParams`,
  `SessionShareResult`, `SessionShare`); `sessions` on `SharesListResult` and
  `session` on `SharesListParams`; `ServerHello.guest` (`GuestHello`); and the
  `not_allowed_for_guest`, `shared_session_not_root`, and
  `invalid_share_label` errors. See [Conversation shares](protocol.md#conversation-shares).

## 1.87.0

- `machines.runtime_token` (`MachinesRuntimeTokenParams`,
  `MachinesRuntimeTokenResult`): the token runtimes that dial in present on
  `/runtime`, which `/ws` refuses
  ([The runtime token](../specs/runtime-token.md)).
- `mcp.server.reconnect` of a top-level server that wants a sign-in answers
  with the server, `needs_auth`, rather than an error.

## 1.86.0

- Share links ([spec](../specs/share-links.md)): `shares.list`,
  `share.create`, `share.update`, `share.revoke`, `shares.revoke_all`, and
  the `shares.changed` notification; `Share`, `ShareCreated`, and
  `ShareExpiry`; `ServerHello.share_url`; `deleted_shares` on
  `project.delete`; the `share_not_found` and `shares_disabled` errors; and
  the built-in `share` permission action. See
  [Share links](protocol.md#share-links).

## 1.85.0

- MCP servers connect on demand
  ([Session tool groups](../specs/session-tool-groups.md)):
  `McpServerState` gains `stopped`, a server no session wants, listed with
  the tools of its last connection.

## 1.84.0

- `runtimes.groups` (`RuntimeGroupsParams`, `RuntimeGroupsResult`,
  `RuntimeToolGroup`, `RuntimeSkill`): what a runtime capability brings at a
  workspace, live or as of the last time it ran
  ([Session tool groups](../specs/session-tool-groups.md)).

## 1.83.0

- Tools sent up front that leave mid-round are announced
  ([Session tool groups](../specs/session-tool-groups.md)): the
  `tools_availability_announced` event (`unavailable` and `available_again`,
  lists of `UnavailableToolGroup { name, source, machine?, available_on,
  tools }`), and `RoundToolDefinition` gains `group` (`RoundToolGroup`) and
  `machines`.

## 1.82.0

- Session tool groups and skills
  ([spec](../specs/session-tool-groups.md)): `session.tools.get` and
  `session.tools.set`; `ToolExposure` (`tool_groups` of
  `ToolGroupRule { selector, state, from_project? }`, `skills` of
  `SkillRule { skill, state, from_project? }`), `ToolGroupSelector`,
  `ToolGroupState` (`on`, `deferred`, `off`), `SkillState`, and
  `ExposureLayer`; `session.create`'s optional `exposure`; a project's
  `defaults.exposure`, copied into its new sessions; the
  `session_tool_exposure_set` event; and `AgentSnapshot.exposure`, the
  agent document's `tool_groups` and `skills`. See
  [Tool groups and skills](protocol.md#tool-groups-and-skills).
- Skills take no permission: the built-in `skill` action is gone, with its
  default (`skill: allow`), and the `skill` tool needs no rule.
  `SkillDescriptor.permission_effect` is always `allow`; `visible` follows
  the session's skill choices. `session.permission.set` still accepts a
  rule for an action named `skill`, which governs nothing.
- Built-in tool groups: `webfetch` moved from `coding` to a group of its
  own, `web`.
## 1.81.0

- Plugin settings ([Plugin web pages and settings](../specs/plugin-web-ui.md)): `plugins.settings.get` and `plugins.settings.set`; `PluginInfo`
  gains `has_settings` and `settings_missing`; the elicitation text input
  gains `secret`.

## 1.80.0

- Plugin pages ([Plugin web pages](../specs/plugin-web-ui.md)):
  `ServerHello` gains an optional `page_ticket`, which the web page keeps in
  its `cookie_page_ticket` cookie to open the plugin pages the daemon serves
  at `/plugins/<name>/`; `PluginInfo` gains an optional `ui_path`, where a
  connected plugin's pages are (`plugins/<name>/`, relative to the page).

## 1.79.0

- `session.fork` cuts as `session.revert` does: a run the prefix would
  leave with nothing but its `run_started` is left out, so a fork to just
  before a message leaves out the run it starts instead of copying it as
  an interrupted run. The prefix no longer needs a submitted user message,
  so a session forks before its first message too. The TUI and the web
  client fork at a user message this way, putting its text in the fork's
  composer, and revert and fork at the end of a reply and before a
  compaction ([Sessions](../sessions/index.md#revert)).

## 1.78.0

- Compaction before the prompt cache expires
  ([Cache-aware idle sessions](../specs/cache-aware-idle.md)):
  `model_usage_recorded` gains an optional `cache_ttl` (`CacheTtlStamp`:
  `ttl_secs`, `0` never expiring, and an open `CacheTtlSource`, `set`,
  `declared`, or `assumed`); `ContextCheckpointCommit` gains an optional
  `reason` (an open `CheckpointReason`, `cache_expiry` with `expires_at`,
  `next_fire`, and `job_id`); `SessionMeta` gains the live
  `cache_compaction` (`PlannedCacheCompaction`: `at`, `expires_at`,
  `next_fire`, `job_id`, `running`); and the engine diagnostic kind
  `cache_expiry_compaction`.
- `AcpAgentDefinition`, `AcpPreset`, and `OnboardingAcpAgentInput` gain an
  optional `cache_ttl`, the declaration's prompt cache lifetime.

## 1.77.0

- `AgentsUpdateResult` gains `templates` (`OfficialTemplate`: `name`,
  `version`), `updated_templates`, and `removed_templates`: the official
  templates the refresh kept and changed, named without their `_` (the
  `_acp` template is `acp`). A template's `_<name>` is no agent ID, so
  before this the answer left templates out.

## 1.76.0

- `EventsSubscribeResult` gains `view_events` on the first page (no
  `cursor`) of a `limit`ed request that has more: how many events the asked
  `view` holds in all, for a client that reads a session's whole history
  page by page to count its progress against. The web client now opens a
  session whole, in the display view, and shows how many of its events
  have loaded.

## 1.75.0

- The agents panel
  ([Onboarding with ACP agents](../specs/acp-onboarding.md)):
  `agents.documents` lists every agent document as an
  `AgentDocumentInfo` (open `AgentDocumentKind` and
  `AgentDocumentOrigin`); `agents.customize`, `agents.set_enabled`,
  `agents.reset`, and `agents.replace` change the user's document of an
  agent (`AgentDocumentParams`, `AgentsSetEnabledParams`), each answering
  its `path` (`AgentDocumentResult`).

## 1.74.0

- Onboarding with ACP agents
  ([Onboarding with ACP agents](../specs/acp-onboarding.md)): `OnboardingStatus` gains `paths` (`OnboardingPaths`: the models
  path's `complete` and `missing`, the ACP path's `complete` and every
  declaration as an `OnboardingAcpAgent`), `acp_presets` (`AcpPreset`),
  `mcp_presets` (`McpPreset`, its place an open `McpPresetPlace`),
  `mcp_servers` (`OnboardingMcpServer`), and `default_agent`. While the ACP
  path is complete, `missing` no longer names `provider` or
  `default_model`.
- `OnboardingRunParams` gains `acp_agents` (`OnboardingAcpAgentInput`),
  `mcp_servers` (`OnboardingMcpServerInput`), and `default_agent`.
- `acp.check { runtime_id, agent }` starts a declared ACP agent and opens a
  session to see it works: an `AcpCheckResult` with an open
  `AcpCheckStage`.

## 1.73.0

- Attachments in assistant messages
  ([spec](../specs/message-attachments.md)): the event
  `assistant_attachment` (`model_turn_seq`, `content_index`, `ordinal`,
  `tag` an `AttachTag`, `outcome` an `AttachmentOutcome`), and the methods
  `attachment.decide` and `attachment.save_asset`. Plugin protocol 1.38.0
  carries the event.
- The `show_asset` tool and `asset_write`'s `show` and `caption` are gone:
  agents show assets with `<attach asset="…"/>`. The `asset` display block
  and the `figure` hint stay, for calls already recorded.

## 1.72.0

- Why agents cannot run
  ([Onboarding with ACP agents](../specs/acp-onboarding.md)):
  `AgentDescriptor` gains `unavailable`, an `AgentUnavailable` (`reason`, an
  open `AgentUnavailableReason`; `target`; `entries`, each an
  `AgentModelEntryStatus` with an open `AgentModelProblem`). The agent
  listing also holds documents that are no agent now: an ACP document whose
  declaration no runtime has, and one whose `inherit` target does not exist
  yet, never runnable.
- `agent_unavailable` gains the optional field `reason`.

## 1.71.0

- Assets across stores ([Assets](../specs/assets.md)):
  `assets.search { project?, scope? }` returns the assets of many stores,
  newest first, with `sessions`, an `AssetSession` (`session`, `title?`,
  `project?`) for each session tree whose own assets it lists. `project` is
  an `AssetProjectFilter` (`project` or `no_project`), every one when
  absent; `scope` an `AssetScope`, both when absent.

## 1.70.0

- Where an ACP agent runs
  ([ACP agents across several machines](../specs/acp-several-runtimes.md)): `RunSelection` gains `acp_runtime`, the runtime the user
  chose to run the selected ACP agent on, and `CronTemplate` the same for a
  job's runs. A session or a selection naming one that it does not attach
  attaches it at the runtime's home before the agent starts.
- Several attached runtimes may offer one ACP agent: it runs on the runtime
  its ACP session started on, else the chosen one, else the first attached
  that offers it and can run it. A session no longer refuses a second
  runtime that offers it; detaching the runtime the agent started on is
  refused, and so is a `session.select_model` naming another runtime for
  it.
- Plugin protocol 1.37.0 carries `acp_runtime` the same way.

## 1.69.0

- Fallback lists for the model fields
  ([fallback lists](../specs/model-fallback-lists.md)): `OnboardingStatus`
  gains `default_model_list`, `small_model_list`, and `utility_model_list`,
  each field as configured, entries `OnboardingModelEntry`
  (`{ model?, field?, variant? }`, exactly one of `model` and `field`,
  `field` an open `OnboardingModelField`); `default_model`, `small_model`,
  and `utility_model` there are the first model each field reaches.
  `onboarding.run` takes the same three lists, refused with
  `invalid_params` beside the same field's single value.
## 1.68.0

- ACP agents' own permission options on approvals
  ([ACP agent permissions](../specs/acp-permissions.md)):
  `ApprovalRequest` gains `agent_options`, the options an ACP agent's
  harness offered with its permission request (`option_id`, `name`, and
  `kind`: `allow_once`, `allow_always`, `reject_once`, or `reject_always`,
  an open set read as `reject_once`), in its order. `approval.respond`
  takes `agent_option`, one of their IDs, whose kind must agree with the
  decision (`approve_once` for an allowing one, `reject` for a rejecting
  one), and the `user_decision` approval step records it. An answer
  without one gets the agent its allow-once or reject-once option.
- An ACP session's approvals no longer depend on the tree's permission
  mode: what cookie's rules leave open always waits for the user, and
  carries no tree grant. A rejection's `feedback` is steered into the
  agent's turn as the user's input.
- Plugin protocol 1.36.0 carries the members the same way.

## 1.67.0

- Assets ([spec](../specs/assets.md); see [Assets](protocol.md#assets)):
  `assets.list`, `asset.get`, `asset.read`, `asset.rename`, and
  `asset.delete` over a `store` (`session`, `project`, or `shared`), and the
  `assets.changed` notification.
- The `asset` display block, a figure of an asset, and the `figure`
  presentation hint.
- `ServerHello` gains `page_url`, the daemon's `[server] page_url`.
- `project.delete` returns `deleted_assets`.
- The plugin protocol (1.35.0) and the runtime protocol (1.15.0) share the
  `asset` display block.

## 1.66.0

- Pinned sessions ([session pins and filters](../specs/session-pins-and-filters.md);
  see [Pinned sessions](protocol.md#pinned-sessions)): `SessionMeta` gains
  `pinned`, true while the user has a root session pinned, and
  `session.pin.set` (`session_ids`, `pinned`) pins or unpins roots,
  answering like `session.unread.set`.
- `session.list` with `active_since` also returns every pinned root, and
  every root that an enabled cron job with a next fire time targets,
  whatever its age.

## 1.64.0

- Less repeated history on the wire
  ([session storage v3](../specs/session-storage-v3.md); see
  [Newest first](events.md#newest-first)):
  - `events.page` takes an optional `header`: `full` (the default), as
    before; `delta`, for a client that holds the header of what starts at
    `before`, which then gets only the header events it lacks or holds
    differently; or `none`, for a page read into a gap, whose header the
    client does not use.
  - To a client of 1.64.0 or newer, a display-view answer
    (`events.subscribe` with `view: "display"`, `events.page`) sends the
    display text of a tool result that repeats its output as a range of
    it: the text in the event is empty, and the answer's `spans` lists each
    (`seq`, `block`, `segment` of a `terminal` block, `start`, `end`). A
    `file_excerpt`'s range holds its numbered lines. Live events and
    `event.read` stay whole.
- `events.subscribe`'s answer has `live: true` when it registered the
  live tail, the daemon owning the session; a client then needs no second
  subscribe once `session.resume` says it owns the session.

## 1.63.0

- History format 2 ([session storage v3](../specs/session-storage-v3.md); see [History formats](events.md#history-formats)): the
  daemon keeps large tool output, ACP option and command lists, and a
  run's model settings chains in the tree's `blobs/` folder, and reads them
  back, so events on the wire stay whole. A converted older log holds a
  `record_omitted` for each ACP live-state record it no longer stores;
  clients of this version show no row for it, and the display view leaves
  it out. `session_created`'s
  `history_format` names the log's format, 2 for a log this build wrote or
  converted, and a client reads a `session_created` of any format.

## 1.62.0

- The frozen context ([frozen context](../specs/frozen-context.md); see [Prompt blocks](events.md#prompt-blocks)):
  - The audit event `context_refreshed { reason, changed }`: a run composed
    the system prompt, the `AGENTS.md` turn, and the memory turn again
    between compactions, and started a new tool round. `reason` is an open
    enum (`engine_updated`, `tools_changed`, `agent_changed`).
  - `agent_md_loaded` and `memory_loaded` have an optional `in_place`: the
    context of a runtime attached between runs, rendered where it was
    recorded.
  - `tool_round_started` has an optional `engine_build`.
  - A run copies the previous run's system prompt and `AGENTS.md` turn
    until a compaction or refresh, on every model, so
    `prompt_blocks_recorded.composed_live` is false on most runs and
    `prompt_blocks_announced` appears on models that do not defer tools too.
  - Plugin protocol 1.34.0 carries the event and the members the same way.

## 1.61.0

- Stale reasoning ([frozen context](../specs/frozen-context.md); see [Stale reasoning](events.md#stale-reasoning)):
  - `model_turn_committed` has an optional `prefix_fingerprint`: the
    SHA-256 of what the request sent before the turn, on a model that binds
    its reasoning to its prefix.
  - `native_replay_cut` has `cause`, an open enum: `refused` (absent means
    this), `prefix_changed`, `provider_dropped`, `compaction`, or
    `refreshed`.
  - A refusal's `native_replay_cut` now comes before the
    `attempt_abandoned` it recovers, and no `native_replay_cut` diagnostic
    follows it.
  - Plugin protocol 1.33.0 carries both members in events the same way.

## 1.60.0

- An ACP agent's live state is no longer stored
  ([store locks and durability](../specs/store-locks-and-durability.md); see [Live-only stream
  output](events.md#live-only-stream-output)):
  - The live-only event `acp_live_update` carries a running call's newest
    `tool_presentation`, the agent's `context` use, or both, each the
    whole new value, as `acp_session_updated` carried them. A subscription
    gets the newest of each when it starts, from a cursor too.
  - `tool_call_terminated` has an optional `presentation`: the call's
    final title, hint, primary argument, arguments, and preview, when they
    differ from those `tool_call_started` stored. It replaces them; the
    tool identity stays.
  - The daemon stores no `acp_session_updated` with `tool_presentation`,
    and one with `context` only before a run's `run_finished`, when it
    changed since the last stored. A client that does not know
    `acp_live_update` drops it, and sees a call's refined presentation when
    the call ends and the context use once per run.
  - Plugin protocol 1.32.0 carries both in events the same way.

## 1.59.0

- Newest-first session history
  ([session storage v3](../specs/session-storage-v3.md); see
  [Newest first](events.md#newest-first)):
  - `events.subscribe` takes an optional `view`, `full` (the default) or
    `display`, which leaves out bookkeeping, superseded settings, and tool
    results' metadata, and cuts tool results over 4 KiB; the result lists
    them in `cut` (`seq`, `bytes`).
  - `events.subscribe` takes `from: "tail"` and an optional `max_bytes`:
    the newest events within the budget, starting at a run, and a `window`
    with the `header` events the state depends on, `older_cursor`, and a
    `gap` inside a run larger than the budget. It goes live as a final page
    does.
  - `events.page` (`session_id`, `before`, optional `view` and
    `max_bytes`) reads older history without a tail.
  - `event.read` (`session_id`, `seq`) returns one stored event whole, or
    `null`.

## 1.58.0

- `acp_session_updated` has an optional `prompt_context_system_prompt`
  beside `prompt_context`: whether cookie gave the agent its context as
  its system prompt (`true`) or ahead of its first prompt (`false`).
  `prompt_context` now holds the parts in a model's system prompt order:
  the agent document's body, the attachments, the tool instructions, the
  skill listing, then the memory snapshot turn. Clients show it as the
  system prompt row, no longer as a row of its own. Plugin protocol 1.31.0
  carries it in events the same way.

## 1.57.0

- `session.list` takes `active_since` and `before` and answers `older`
  ([session storage v3](../specs/session-storage-v3.md)): with
  `active_since`, the root sessions last active since then and every unread
  or busy one whatever its age; with `before`, the cursor a previous answer
  returned as `older`, the sessions last active before it, back to the start
  of the newest month that holds any. `older` is absent once nothing is
  older. Without either, every root session.

## 1.56.0

- Official agents and model tiers
  ([machines on demand](../specs/machines-on-demand.md)):
  - `agents.update` refreshes the official agents now, as `skills.update`
    does the skills: `enabled`, `agents` (each `id` and `version`),
    `updated`, `removed`, and an optional `error`.
  - An `AgentDescriptor` has `official` (default `false`) and an optional
    `official_version`; `unset_models` may name `utility_model`.
  - `ModelCatalogView` has an optional `default_agent`, `[agents] default`:
    the agent a client preselects for a new session.
  - Onboarding: `OnboardingStatus` and `OnboardingRunParams` have an
    optional `utility_model`; `missing` may hold `default_agent`, and no
    longer holds `small_model`, which is optional. There is no starter kit:
    `onboarding.preview` refuses with `onboarding_kit_unavailable`, and
    `onboarding.run` ignores `install_kit` and `source` and writes no files,
    fetching the official agents first when the default agent is missing.
- Files the model only names
  ([machines on demand](../specs/machines-on-demand.md)):
  `artifact.upload.begin` takes an optional `kind`, `media` (the default)
  or `file`. A `file` upload is any file, up to the same 25 MiB, stored as
  `application/octet-stream`; it reaches the model as its label, `[file
  report.zip, 3.2 MB, artifact 5f2c81d0]`, which names it for `transfer`.
  Admission no longer refuses a file part the run's model does not take
  inline: the model sees its label, with the reason it is not shown.

## 1.55.0

- `runtimes.connect` and `runtimes.disconnect` (`runtime_id`, answering the
  `runtime` as `runtimes.list` reports it) connect a runtime the daemon
  starts without opening an instance, to try that it starts, and disconnect
  it; disconnecting is refused while a run or background call uses it (see
  [Connecting by hand](protocol.md#connecting-by-hand)).
- `RuntimeListing` has `active_runs` and `background_calls`, omitted when
  zero: the active runs of sessions that attach the runtime and the
  background calls executing on it. `runtimes.changed` announces a change
  to either.

## 1.54.0

- Two audit events ([stable prompt prefix](../specs/stable-prefix.md)): `prompt_blocks_recorded` (`blocks`, each a `key`, `start`, and
  `len` in bytes of the run's `composed_prompt`, and `composed_live`) before
  a run's first request, and `prompt_blocks_announced` (`blocks`, each a `key`
  and an optional `text`), the instructions that changed since the system
  prompt carried them, rendered in place as a user turn
  Plugin protocol 1.30.0
  carries them in events the same way.

## 1.53.0

- A `tool_round_started` tool has an optional `source` (`label`, `tool`): the
  attachment, or the label its provider composes under, and the tool's own
  name, for a runtime's tool. A round's tools keep their published names
  until it ends ([stable prompt prefix](../specs/stable-prefix.md)). Plugin protocol 1.29.0 carries it in events the same way.

## 1.52.0

- `acp_session_updated` has an optional `prompt_context`: the text blocks
  an ACP session's first prompt carried ahead of the input, as sent, so
  clients show what the agent reads beyond the conversation. Plugin
  protocol 1.28.0 carries it in events the same way.

## 1.51.0

- `SessionMeta` has an optional `unread` (left out when false): a root
  session with a finished turn, an approval, or a question the user has not
  seen ([unread sessions](../specs/unread-sessions.md)). The daemon marks it
  when a settle or a needs-you push signal comes while nobody is present on
  the tree, and `client.presence` on the tree marks it read;
  `sessions.changed` `upserted` announces each change.
- `session.unread.set` (`session_ids`, `unread`) marks root sessions unread
  or read, answering the `changed` ones and the `skipped` ones with a
  `reason` (`session_not_found`, `not_a_root_session` with its
  `root_session_id`).

## 1.50.0

- `acp_session_updated` has an optional `background_ended`
  (`AcpBackgroundEnded`: `tool_call_id`, `tool`, `display`, `started_at`,
  `exit_code`, `signal`): a command of an ACP agent's that ran in the
  background ended. Clients show it as a background call's report, so a
  wake the end causes no longer arrives unexplained
  ([ACP v2](../specs/acp-v2.md)).

## 1.49.0

- Providers can be connected by a browser sign-in instead of typed
  credentials ([Sign in with ChatGPT](../specs/chatgpt-sign-in.md)).
  `ProviderDescriptor` has an optional `sign_in_methods`
  (`SignInMethodDescriptor`: `id`, `display_name`, `redirect_path`) and
  `sign_in_account` (`SignInAccountDescriptor`: `email`,
  `sign_in_required`). A sign-in method is never listed in `auth_methods`.
- `provider.auth.begin` (`provider_id`, `method`, `redirect_uri`, null for
  the daemon to catch the redirect itself), `provider.auth.complete`
  (`provider_id`, `callback_url`), and `provider.auth.cancel` run it; the
  daemon holds the PKCE verifier and the tokens. `provider.auth.completed`
  announces a sign-in whose redirect the daemon caught.
- `provider.connect` refuses a sign-in method with
  `provider_sign_in_rejected`, the error of every failed `provider.auth.*`
  request.

## 1.48.0

- `model_tools_published` has an optional `deferred_tool_names`: the tools
  of `tool_names` the request sent deferred and not yet loaded, which
  clients show as searchable apart from the provided ones
  ([deferred tools in cookie](../specs/deferred-tools-cookie.md)).
  Each must also be in `tool_names`. Plugin protocol 1.26.0 carries it in
  events the same way.

## 1.47.0

- MCP server definitions (`mcp.server.*`) take `always_load`,
  `always_load_tools` (patterns over the server's own tool names, none
  empty), and `instructions` (absent reads as `true`), for
  [deferred tools](../specs/deferred-tools-cookie.md): tools sent
  up front, and whether the server's `initialize` instructions are its
  summary. A `server_tools` entry has `always_load: true` for a tool sent up
  front. Runtime protocol 1.11.0 carries the instructions and the flag in
  MCP reports.
- Plugin protocol 1.25.0: the initialize result's optional `summary`, what
  the plugin's tools are for, shown with them in deferred tool
  announcements.

## 1.46.0

- `ConfigStatus` has an optional `deferred_tools`, a list of
  `DeferredToolsMark` (`provider_id`, `model_id`, `reason`, `age_seconds`):
  the models the daemon sends every tool up front after they refused
  deferred tools ([deferred tools in cookie](../specs/deferred-tools-cookie.md)).

## 1.45.0

- A summary checkpoint's `folded_tools` (`context_checkpoint_committed`,
  `internal_summary` only, left out when empty): the deferred tools loaded
  before it, and the previous checkpoint's. The next tool round declares
  them up front ([deferred tools in cookie](../specs/deferred-tools-cookie.md)). Plugin protocol 1.24.0 carries it in events the same way.

## 1.44.0

- Deferred tools ([deferred tools in cookie](../specs/deferred-tools-cookie.md)):
  a model that loads tools natively is sent MCP and plugin tools deferred,
  with `tool_search` and `tool_load` to find and load them.
  - `tool_round_started` (`tools`, `prompt_groups`): the eager tools a
    session declares until its next compaction.
  - `deferred_tools_announced` (`added`, `removed`, each a list of groups
    with `name`, `source` (`mcp`, `plugin`, `builtin`, open), an optional
    `summary` and `untrusted`, and `tools`): what became loadable, and what
    left, as the model was told.
  - A tool result's `loaded_tools`: the deferred tools it loaded.

  Both events are skippable audit events. Plugin protocol 1.23.0 carries
  them, and the result field, in events the same way.

## 1.43.0

- `runtimes.agents.*` take `runtime_id` `global` for the top-level
  `[acp.agents]` table: ACP agents every runtime offers, which a runtime's
  own declaration of the same key replaces there. A `global` declaration is
  `available` while some runtime runs it.

## 1.42.0

- `crons.create` and `crons.update` take `max_runs` as a whole number of 0
  or less for no limit, besides `"unlimited"`. Jobs still report no limit
  as `"unlimited"`.

## 1.41.0

- `acp_session_updated` has `compaction` (`compaction_id`, `state`,
  `summary`), a compaction of the ACP agent's own, recorded as it starts
  and as it ends, and `session_message` (`direction`, `peer`, `text`), a
  message between the agent's sessions. Both were `notice`s before; clients
  show them as the session's own compaction and as producer messages. A
  compaction's end the agent repeats is recorded once. Plugin protocol
  1.22.0 carries them in events the same way.

## 1.40.0

- A background call may be an ACP agent's own command still running after
  its call ended ([ACP v2 spec](../specs/acp-v2.md)), such as
  Claude Code's backgrounded commands: `agent_task: true`, its terminal as
  `job`. `session.background.stop` refuses it; it leaves the list when the
  command's terminal exits. An idle `daemon.restart` waits for it, and it
  counts in `background_calls`.

## 1.39.0

- The ACP agent's own subagents ([ACP v2 spec](../specs/acp-v2.md)) are child sessions of its session: `delegated` in origin, listed by
  `session.children` and `session.tree`, whose log starts with
  `acp_session_started` `how: subagent`. Their runs are the subagent's own
  work, started by an `acp_agent` message ("Started with a task", the task
  as its body); they report nothing to the parent and take no prompts. Plugin protocol 1.21.0
  carries it in events the same way.

## 1.38.0

- Work an ACP agent starts on its own ([ACP v2 spec](../specs/acp-v2.md)), such as Claude Code's follow-up after a background
  command, is a run started by a producer message of the new owner
  `acp_agent { agent }` (description "Woke on its own"). Plugin protocol
  1.20.0 carries the owner in events the same way.

## 1.37.0

- Clients change a runtime's `[runtimes.<id>]` table ([runtime management
  spec](../specs/runtime-management.md)) (see [Runtime tables](protocol.md#runtime-tables)):
  - `mcp.server.add`, `edit`, `remove`, and `set_enabled` take an optional
    `runtime_id`; without it, or with `global`, they act on the top-level
    `[mcp]` servers as before.
  - `mcp.server.rename { runtime_id?, name, new_name }`.
  - `McpServerDefinition.scope`: a runtime server's `runtime` or
    `workspace`.
  - `runtimes.agents.list`, `set`, `remove`, and `rename`, and their types
    `RuntimeAgentDeclaration`, `AcpAgentDefinition`, `RuntimesAgentsResult`,
    and `RuntimesAgentsRenameResult`.

## 1.36.0

- `McpServerInfo.server_tools` ([runtime management
  spec](../specs/runtime-management.md)): every tool the server
  lists, by its own name and in its order, as `McpServerTool { name,
  filtered }`; absent while it has listed nothing.
  Runtime protocol 1.9.0 adds the same list to `McpServerReport`.

## 1.35.0

- An `idle` `daemon.restart` waits for background calls too: a call still
  running in the background, or one whose result is not yet committed,
  holds the restart, since the shutdown ends it without a report:
  - `DaemonRestartResult.background_calls` and
    `DaemonRestartingNotification.background_calls`: the pending background
    calls, omitted when zero.
  - `daemon.restarting` is sent again whenever the count changes.

## 1.34.0

- Held sessions ([held sessions spec](../specs/held-sessions.md)): a session
  whose run the user stopped, or whose runs failed past `[model_retry]
  standard_retries`, is held until it is resumed:
  - `automatic_runs_held { reason }` and `automatic_runs_resumed {}`, new
    runless state events. `reason` (`HeldReason`) is open: `stopped`, or
    `failing` with `failures` and an optional `error`.
  - `SessionMeta.held`: the reason while the session is held.
  - `session.held.resume { session_id }` → `{ resumed }`: clears the hold
    and lets what waits run; `resumed: false` for a session that is not
    held. A message the user sends clears it too.
  - The cron skip reason `session_held`.
  - While held, `producer.send` from a plugin or runtime answers
    `producer_rejected` with the hold in its detail, and `send_message` from
    an agent other than the session's parent fails with
    `send_message:recipient_held`. Plugin protocol 1.19.0: plugins receive
    the new events.

## 1.33.0

- `native_replay_cut { through_seq }`, a new state event
  ([thinking-replay recovery spec](../specs/thinking-replay-recovery.md)):
  the provider refused a replayed reasoning block bound to a conversation
  prefix that changed since, and the reasoning of every turn committed at or
  before `through_seq` is no longer replayed. A `diagnostic` of kind
  `native_replay_cut` beside it says so in the transcript. Plugin protocol 1.18.0: plugins receive the event.

## 1.32.0

- An ACP agent's document may run another declaration (`acp.agent`), so
  several agents can run one declaration, each with its own permissions,
  mode, and body. `AgentRuntime.agent` then differs from the agent's ID:
  it names the declaration, and clients show it beside the runtime
  (`claude on local`).

## 1.31.0

- `session.recall_input` takes back any client's pending or queued input, not
  only the caller's: the recall is recorded under the caller's origin and the
  content goes back to the caller. `not_owner` is no longer answered.

## 1.30.0

- Push notifications ([push notifications spec](../specs/push-notifications.md)):
  - `notifications.get`, `notifications.subscribe`,
    `notifications.unsubscribe`, and `notifications.test`: the daemon's
    VAPID public key and the browsers it pushes to (`PushSubscription`:
    `id`, `label`, `push_service`, `created_at`, `last_sent_at`,
    `last_error`). `NotificationsTestStatus` is open; an unknown value reads
    as `unknown`.
  - `notifications.changed`, sent to every connection when a subscription
    is added, changed, or removed.
  - `client.presence`: the session a connection shows the user, or `null`,
    so the daemon does not push what is on screen.
  - The errors `push_subscription_not_found`, `push_subscription_invalid`,
    and `push_unavailable`.

## 1.29.0

- Native compaction beside the summary ([native compaction spec](../specs/native-compaction.md)):
  - The `internal_summary` checkpoint of `context_checkpoint_committed` has
    an optional `native` (`CheckpointNativeWindow`: `window`,
    `source_through_seq`), the provider window compacted from the same
    events. Plugin protocol 1.17.0
    carries it too.
  - The `native_window` checkpoint is no longer written; earlier logs keep
    reading.
  - `ConfigStatus` has an optional `native_compaction`, a list of
    `NativeCompactionMark` (`provider_id`, `state`, `reason`,
    `age_seconds`): the providers the daemon stopped attempting native
    compaction for (`unsupported`) or whose windows it ignores
    (`rejects_windows`). `NativeCompactionState` is open; an unknown value
    reads as `unknown`.

## 1.28.0

- The approval reviewer ([approval reviewer spec](../specs/approval-reviewer.md)):
  - `ApprovalInternalDecision` has an optional `rationale`, the reviewer's
    one-sentence reason for its verdict, at most 300 characters.
  - `ApprovalReasonCode` has the value `internal_agent_failed`: the reviewer
    failed (an error, a timeout, an unparseable reply, or no model), so the
    evaluated step escalates and no permission mode approves it for the
    user.
    The `escalated` step that follows keeps the reason `escalated`.
  - The `escalated` approval step has an optional `expires_at`, when the
    user's window to answer ends, which starts at the escalation; the
    approval's record (`approval.list`) carries the step's.
  - New event `permission_mode_set` (`mode`), which a root session records
    outside its runs when its tree's permission mode changes. Plugin
    protocol 1.16.0 carries these too.

## 1.27.0

- `FrozenOpenAiPromptCacheTtl` (the `ttl` of an `openai` frozen cache
  strategy, in `run_started` and delegation events) gains `12h`, OpenAI's
  12-hour lifetime for the Responses API, and is now an open enum: a value
  a reader does not know reads as `30m`. Plugin protocol 1.15.0 carries it
  too.

## 1.26.0

- ACP agents ([ACP agents spec](../specs/acp-agents.md), input
  and pickers):
  - `AgentRuntime` (an entry of `AgentDescriptor.runtimes`, and `runtime`)
    has `options`, the config options a new ACP session of the agent starts
    with on that runtime as the daemon last saw them, with the agent
    document's `acp.mode` and `acp.config` applied, and `input_media`, the
    files the agent takes in a prompt (`image`, `audio`, `text`).
  - `session.create` takes `agent_options` (`[{ option_id, value }]`): the
    values the session's new ACP sessions start with, on top of the
    agent document's `acp.config`. Send it only to a daemon of 1.26.0 or
    later.
  - `acp_session_updated` has `starting_options`, those values, recorded as
    the session is created. Plugin protocol 1.14.0 carries it too.

## 1.25.0

- Questions an agent asks the user ([ACP agents spec](../specs/acp-agents.md), elicitation; [Questions](protocol.md#questions)):
  - New events `elicitation_requested` (`elicitation_id`, `agent`, optional
    `tool_call_id`, `message`, and a `form` of typed `fields` or a `url`)
    and `elicitation_resolved` (`action` `accept`/`decline`/`cancel`, an
    accepted form's `content`, `answered_by`, and the daemon's `reason`).
    Plugin protocol 1.13.0 carries them too.
  - New method `elicitation.respond` (`session_id`, `elicitation_id`,
    `action`, and `content` for an accepted form), with the new errors
    `elicitation_not_pending` and `elicitation_answer_invalid`.

## 1.24.0

- ACP agents ([ACP agents spec](../specs/acp-agents.md),
  session lifecycle): `acp_session_started` has the `how` value `forked`
  (the agent's `session/fork` of a session a fork or a revert left behind) and the optional `forked_from`, the
  agent's session it was forked from. `acp_session_updated` has the
  optional `detached` (`acp_session_id`, `reason` `forked` or `reverted`,
  and the optional `message_id` of the agent's last message the session
  keeps): a fork or a revert left that ACP session behind, so the agent's
  next turn branches off it instead of resuming it. `acp_session_started`
  also has the optional `fork` (the agent offers `session/fork`) and
  `fork_point` (its fork takes a fork point), and `acp_session_updated` the
  optional `fork_point`, found once the daemon has asked the agent. Plugin
  protocol 1.12.0 carries them.
- New error `acp_agent_unsupported` (`reason`): `session.revert` or
  `session.fork` would cut into the conversation of an ACP agent that
  cannot fork it there.

## 1.23.0

- ACP agents ([ACP agents spec](../specs/acp-agents.md),
  display round): `acp_session_updated` has the optional `context`
  (`used`, optional `size`), the agent's context use from its latest
  `usage_update`, which clients show as the session's context.
- `AcpConfigOption` has the optional `kind` (`select`, left out, or
  `boolean`). A boolean option's `current_value` is `true` or `false`, and
  its `values` are `true` (On) and `false` (Off); `session.agent_option.set`
  takes `"true"` or `"false"` for it.
- Plugin protocol 1.11.0 carries both in the events plugins receive.

## 1.22.0

- Onboarding ([default models and onboarding spec](../specs/default-models-and-onboarding.md)):
  - New methods `onboarding.get` (whether the daemon is set up: `ready`,
    `missing`, `providers_connected`, `default_model`, `small_model`),
    `onboarding.preview` (what installing the starter kit from a release or
    a sent archive would do, per file), and `onboarding.run` (sets the
    models and installs the kit as one change, or refuses with the new error
    `onboarding_incomplete` and writes nothing). A kit that cannot be
    fetched or used is the new error `onboarding_kit_unavailable`.
  - New notification `onboarding.changed`, the new `onboarding.get` answer,
    to every connection.
- `AgentDescriptor` has the optional `unset_models`: the configuration
  fields (`default_model`, `small_model`) its `models` entries name that are
  not set.
- The frozen `${parent_model}` fallback of an internal agent definition in
  `run_started` has the optional `variant` that replaces the parent model's
  variant. Plugin protocol 1.10.0 carries it too.
- Official skills: the skill source `official` (runtime protocol 1.8.0 carries it
  too), the optional `version` of
  an official skill's `SkillDescriptor`, `skills.list` without a
  `session_id` for the daemon's own skills, and the new method
  `skills.update`, which refreshes the official skills now.

## 1.21.0

- ACP agents ([ACP agents spec](../specs/acp-agents.md),
  naming) are named by the key of their runtimes' declarations (`claude`), not `<runtime>-<agent>`, and every runtime that declares an
  ID offers the one agent: `AgentDescriptor` has `runtimes`, every runtime
  that offers it (`runtime_id`, `agent`, `available`); `runtime` stays for
  an agent exactly one runtime offers. A session runs the agent on
  the one runtime it attaches that offers it; with none or two, creating the
  session, starting a run, or delegating is refused, and so is attaching a
  second runtime that offers a session's ACP agent.

## 1.20.0

- ACP agents ([ACP agents spec](../specs/acp-agents.md)), all optional
  members:
  - `acp_session_started` has `steering`: the agent takes messages into its
    running turn (its steering extension). Clients label the Steer button
    as queueing for a session whose agent does not.
  - `acp_session_updated` has `notice` (`severity` `info`, `warning`, or
    `error`, `title`, optional `description`): a notice of the agent's, or
    a compaction it reported; `steered` (`user_inputs`, the
    `user_input_submitted` sequence numbers, and `producer_messages`): input
    delivered into the running turn; and `tool_presentation`
    (`tool_call_id`, `presentation`): a new title, hint, primary argument,
    arguments, and preview for one of the agent's tool calls whose raw
    input arrived after it started.
- The plugin protocol is 1.9.0 for the same event members.

## 1.19.0

- Clients restart the daemon ([engine configuration spec](../specs/engine-configuration.md)):
  - New method `daemon.restart` (`when`: `idle`, the default, or `now`),
    answering `scheduled` and `active_runs`, and the notification
    `daemon.restarting` (`when`, `active_runs`, optional `reason`).
  - New errors `restart_unsupported`, for a daemon that cannot relaunch
    itself, and `daemon_restarting`, for a run asked for while an `idle`
    restart waits.
  - The cron skip reason `daemon_restarting`.
  - A restarting daemon closes client connections with WebSocket close code
    1012 and the reason `restarting`.

## 1.18.0

- `ConfigStatus` (in the results of `config.get`, `config.apply`, and
  `config.reload`) has the optional `diagnostics`: what the applied
  configuration names that does not exist yet, such as a delegation target
  no agent has (an ACP agent whose runtime has not reported it, or a typo).
  The configuration applies anyway; a diagnostic clears once the agent
  appears.

## 1.17.0

- ACP agents ([ACP agents spec](../specs/acp-agents.md), phases 1 to 3):
  external coding agents a runtime hosts take a session's or a subagent's
  turns over the Agent Client Protocol.
  - `AgentDescriptor` has the optional `runtime` (`runtime_id`, `agent`,
    `available`) for an agent a runtime hosts, listed as
    `<runtime>-<agent>` with the synthetic model `acp/<agent ID>`.
  - New events `acp_session_started` (the agent's ACP session: agent,
    runtime, ACP session ID, cwd, protocol version, agent info, and whether
    it was new, resumed, or loaded) and `acp_session_updated` (the agent's
    `commands`, `options`, and `plan`). The plugin protocol, 1.8.0, carries
    them too.
  - The display block `plan` (`entries` of `content`, `status`, and an
    optional `priority`), also part of runtime protocol 1.7.0 and plugin protocol 1.8.0.
  - The tool source `acp` (`agent`, `runtime_id`) of the calls an ACP agent
    reports.
  - New method `session.agent_option.set` (`session_id`, `option_id`,
    `value`), answering the session's agent `options`.
- Runtime protocol 1.7.0 adds the agents' declarations, relay, and MCP
  bridge (see the [runtime protocol](runtime-protocol.md#acp-agents)).

## 1.16.0

- MCP tool filters ([MCP tool filters spec](../specs/mcp-tool-filters.md)):
  - `McpServerDefinition` (in `mcp.server.list`, `mcp.server.add`,
    `mcp.server.edit`, and their results) has the optional `include_tools`
    and `exclude_tools`, pattern lists over the server's own tool names.
  - `McpServerInfo` has the optional `filtered_tools`: how many of the tools
    the server lists its filters left out, absent when none were. Runtime
    protocol 1.6.0 adds the same member to an MCP server report, so a
    runtime's servers say it too.

## 1.15.0

- Cron jobs ([cron spec](../specs/cron.md)): the daemon keeps
  scheduled prompts in `crons.json` and fires them into a session or into a
  new session per fire.
  - New methods `crons.list`, `crons.create`, `crons.update`,
    `crons.delete`, and `crons.run`, and the notification `crons.changed`;
    new errors `cron_not_found`, `cron_invalid`, and `cron_store_failed`.
  - `SessionMeta.cron` (`{ job_id, fired_at }`), also the optional `cron`
    member of `session_created`, names the job whose fire created a run
    session.
  - `WaitingOn::ScheduledJob` (`scheduled_job`): an enabled job with a next
    fire targets the session.
  - A fire's prompt is a producer message whose `producer_owner` is
    `external` with `source` `cron:<job id>` and `name` `scheduled`.
  - The built-in permission action `cron`.
  - Plugin protocol 1.7.0 too.

## 1.14.0

- Memory that stays worth keeping ([memory spec](../specs/memory.md#169-addendum-2026-10-22-memory-that-stays-worth-keeping)):
  - A new audit event, `memory_changed { change, url }`, records each
    write, edit, or delete a model's memory tool makes; `change` is the open
    enum `MemoryChangeKind` (`saved`, `edited`, `deleted`; an unknown value
    reads as a change). A transcript shows it as one line, such as `Saved
    project://cookie-agent/release`. Plugin protocol 1.6.0 too.
  - `memory_loaded` records when the snapshot was taken (`taken_at`), and
    each memory it shows, whole or as an index line, carries the optional
    `modified`, `size`, and `max_size` (`MemoryDocumentStatus`, flattened
    into `MemorySnapshotCategory`, `MemorySnapshotMemory`, and
    `MemorySnapshotIndexEntry`); a `size` above `max_size` marks a memory
    over its limit. A snapshot without `taken_at` was taken by an earlier
    daemon, and a run takes a new one.
  - `memory.list` entries (`MemoryInfo`) carry the optional `created`,
    `modified`, `last_read`, and `max_size`; `memory.read` (`MemoryReadResult`)
    carries `created`, `modified`, `size`, and `max_size`. `memory.write`
    and `memory.delete` keep their revisions. A `memory.write` that would
    leave a memory over its limit is `memory_refused`.

## 1.13.0

- Runtime-scoped MCP servers (`scope = "runtime"` on a runtime template's
  server; runtime protocol 1.5.0): `McpServerInfo` has the optional `scope`,
  `runtime` or `workspace` (an open enum; an unknown value reads as
  `workspace`), for a server a runtime other than `global` hosts.
  `mcp.server.list` lists a runtime-scoped server once, without a
  `workspace`, with its live state, and, while no instance of a connected
  runtime hosts it, a workspace-scoped server without a `workspace`,
  `disconnected` with the message "starts when a workspace opens", so a
  client shows a runtime's servers before any session opens a workspace of
  it. `mcp.server.reconnect` without a `workspace` reconnects a
  runtime-scoped server; for a waiting workspace-scoped one it fails. A
  runtime-scoped server's failure names no `workspace` and reaches the
  sessions attached to any instance of its runtime.

## 1.12.0

- `mcp.server.list` lists the MCP servers a dial-in runtime hosts from
  `[runtimes.local.mcp]` on its own machine. Such a server has the new
  `McpConfigSource` value `machine` (an open enum value) and an empty
  `definition` (no `command` or `url`); its `state`, `tool_count`, and
  `message` are live as for any server. A failure of one is now also among
  the failures a client hears when it subscribes to a session.
- A `memory_loaded` snapshot holds only what the run's `memory` rules let
  it read ([memory spec](../specs/memory.md#75-addendum-2026-10-22-the-snapshot-follows-the-read-rules)):
  a memory they allow is shown as before, one they ask for is listed by URL
  and description only, in the new `MemorySnapshot.user_listed` (user
  categories) and `MemorySnapshotAgent.listed` (the agent's file; a project
  overview they ask for joins the project's `memories`), and one they deny
  or do not match is left out and not counted. `MemorySnapshot.rules`, a
  fingerprint of the rules it was taken under, makes a run whose rules
  changed take a new snapshot. All three are optional; plugin protocol
  1.5.0 too.

## 1.11.0

- MCP OAuth from the web client ([spec](../specs/web-mcp-oauth.md)):
  `mcp.auth.begin` accepts an `https` `redirect_uri` (a host, no user info,
  no fragment, any path and query) and plain `http` to `localhost` as well as
  to a loopback IP literal, with or without a port, path, or query. The web
  client uses its own page with `?oauth=callback`. A dynamic registration
  is made for each flow's redirect (`application_type` `web` for an `https`
  one, `native` for loopback); a configured `client_id` is used as is.
- `mcp.auth.complete` also requires the redirect's own query parameters
  (such as `oauth=callback`) in the `callback_url`.

## 1.10.0

- The machine registry remembers where runtimes ran
  ([memory spec](../specs/memory.md#168-addendum-2026-10-21-the-registry-remembers-where-runtimes-ran)):
  a runtime that is not connected keeps the machine it was last seen on, by a
  new `assigned_by` reason, `last_seen` (an open enum value). `MachineInfo` in
  `machines.list` gains `remembered`, the offline runtimes it remembers
  (`RememberedRuntime`: `runtime_id`, `assigned_by`, `platform`, `home`,
  `last_seen`). `runtimes.list` gives such a runtime its remembered `machine`,
  `platform`, and `home`.
- `machines.forget_runtime { runtime }` drops an offline runtime's record and
  answers with the machines afterwards, with the error codes
  `runtime_not_remembered` and `runtime_still_connected`. `machines.forget`
  no longer counts remembered offline runtimes, and drops their records.
- Delegating to runtimes ([spec](../specs/runtime-delegation.md)):
  `SessionMeta` gains `delegated_attachments`, a root session's record of the
  attachments its subagents brought, folded from the new runless state event
  `delegated_attachments_added { child_session_id, attachments }` (plugin
  protocol 1.4.0 too). `sessions.changed` `upserted` announces it.
- `list_runtimes` joins the built-in permission actions that
  `session.permission.get` lists.

## 1.9.0

- `SessionMeta` gains `waiting_on`: what will start the session's next run
  without the user, each kind once, omitted when nothing will. Kinds
  (an open enum `WaitingOn`): `goal` (the root's goal is active; folded from
  the goal events, so the metadata cache keeps it), `background_call` (a
  background call is running), `subagent` (a direct child runs a turn on its
  own, or a background delegation is queued or running), and
  `external_producer` (a plugin or runtime holds a live producer
  registration for the session). The last three are the daemon's live state,
  never cached, and end with it. It is reported whatever `status` says;
  clients show a running session as running first (see
  [What a session waits on](protocol.md#what-a-session-waits-on)).
- `sessions.changed` `upserted` announces every change of `waiting_on`: a
  goal activated, paused, resumed, completed, or cancelled, a background
  call detached or reported, a child's turn started or ended, a registration
  made or dropped.

## 1.8.0

- Projects: `projects.list`, `project.get`, `project.create`,
  `project.update`, and `project.delete` manage named bodies of work, each
  with an ID, a name, an optional emoji, default attachments and agent, an
  `AGENTS.md`, and a memory folder; `projects.changed` announces every
  change (see [Projects](protocol.md#projects)). They come with the error
  codes `project_not_found`, `project_name_taken`, `project_changed`,
  `project_invalid`, `project_sessions_running`,
  `project_root_session_only`, and `project_store_failed`.
- Sessions in projects: `session.create` takes an optional `project`, whose
  default runtimes the session attaches when the creation omits `runtimes`;
  `session.project.set` moves a root session into a project or out of one;
  `session.list` takes an optional `project` filter (an ID, or `"none"`);
  `SessionMeta` gains `project`.
- Events (plugin protocol 1.3.0 too): the state event `session_project_set`,
  `memory_loaded`'s optional `project` (the overview and an index of the
  project's memories), and `agent_md_loaded`'s optional `project`, which
  names a project's `AGENTS.md`.
- A `project://` memory write, from `memory.write` as from a model, is
  `memory_refused` unless the project exists; the first write no longer
  creates the project. A project's `overview` memory keeps the daemon's
  description, reported in `memory.write`'s `notice`.

## 1.7.0

- Paths and runtimes: `SessionMeta` gains `attachments`, the session's
  runtime attachments now (`RuntimeAttachment`: `name`, `runtime_id`,
  `capability`, `kind`, `workspace`), kept current on attach and detach,
  which also announce the session with `sessions.changed` `upserted`; session
  lists can show and filter sessions by runtime and workspace without a
  `session.get` each. `RuntimeListing` in `runtimes.list` gains `home`, the
  home directory the runtime reported (runtime protocol 1.3.0), which clients
  show the runtime's paths under as `~/…` (see [Runtimes](protocol.md#runtimes)).
- A new root session's `cwd_identity` is decided at creation, once its
  attachments have opened: the canonical workspace its first attachment with
  a workspace reported, else `cwd` canonicalized on the daemon's machine (as
  given when that fails). A client's `~/x` and another's `/home/ada/x`
  attaching one workspace now give one identity. Sessions created before keep
  the identity they stored.

## 1.6.0

- `memory.write` results carry an optional `notice`: what the daemon kept in
  place of the text it was given. The daemon now keeps a memory file for
  every agent and owns its description and two keywords, so a write of an
  `agent://` file that changes them keeps the daemon's and says so (see
  [Memory](protocol.md#memory)).

## 1.5.0

- Session deletion: `session.delete { session_id, expected_last_seq }`
  deletes a root session's whole tree from disk and returns the `deleted`
  session IDs, the root first; every connection gets `sessions.changed`
  `removed` for each (see [Delete](protocol.md#delete)). It comes with the
  error codes `not_a_root_session`, `session_tree_running`, and
  `session_changed`, besides the existing `session_not_found` and
  `session_owned_elsewhere`.

## 1.4.0

- Memory for clients: `memory.list`, `memory.read`, `memory.write`, and
  `memory.delete` list, read, and change the daemon's memory files for the
  user, with no session (see [Memory](protocol.md#memory)). They come with
  the error codes `memory_url_invalid`, `memory_not_found`, `memory_exists`,
  `memory_revision_mismatch`, `memory_invalid`, `memory_refused`,
  `memory_busy`, and `memory_store_failed`. The `memory.changed`
  notification reaches every connection when a memory file changes through
  the daemon.

## 1.3.0

- A new state event, `memory_loaded`, records the memory snapshot a
  session's model sees from a run on: user categories, the run's agent's
  memory, and an index of the session's machines' memories (see
  [Events](events.md#memory-snapshots)). An event without `agent` records
  that memory is no longer available. The plugin protocol is `1.2.0` for the same event.
- `memory` and `memory_write` join the built-in permission actions that
  `session.permissions.get` lists.

## 1.2.0

- Machines: the computers runtimes run on. `machines.list`,
  `machines.rename`, `machines.assign`, `machines.unassign`,
  `machines.merge`, and `machines.forget` read and change the daemon's
  machine registry (see [Machines](protocol.md#machines)), with the error
  codes `machine_not_found`, `machine_name_taken`, `machine_in_use`,
  `machine_memory_conflict`, `machine_merge_self`, `runtime_not_pinned`, and
  `machine_store_failed`. The `machines.changed` notification reaches every
  connection when the registry changes, and each `runtimes.list` entry
  gains `machine`.

## 1.1.0

- A new audit event, `record_omitted { omitted_type }`, stands in for a record
  its writer deliberately did not carry over, at that record's sequence, run,
  and time. A fork writes one for each of its source's `delegation_reserved`,
  `delegation_progressed`, and `delegation_finished` records: the fork keeps
  the conversation but not the subagents, which stay the source's (see
  [Events](events.md#delegation)). Plugin protocol 1.1.0 carries it.

## 1.0.0

- The client protocol froze; the plugin and runtime protocols froze at
  `1.0.0` too, and session history is history format 1. No `0.x` build
  connects to a 1.x one.
- A tool result's `display` is always whole and required.

## Before 1.0.0

Versions 0.51.0 and 0.52.0 made the version a semver string, moved errors to
the registry's codes, and added media input; earlier builds sent an integer
version, from 34 to 50.
