# Restart recovery and the queue box

Status: **implemented** (2026-12-08; phase 1 in client and plugin protocol
3.0.0, phase 2 in client protocol 3.1.0), with the user's decisions in
[section 9](#9-decisions) and the implementation notes in
[section 10](#10-implementation-notes-phase-1) and
[section 11](#11-implementation-notes-phase-2).

## 1. Problem

When the daemon goes down with a run in flight, the run ends in one of two
ways:

- **A crash, a kill, or a run still stuck when shutdown's wait ran out.**
  The next daemon repairs the session when it first opens it for writing
  (adoption, `Engine::ensure_session_owned` in
  `crates/engine/src/runtime/messaging/mailbox.rs`). `reconcile_session`
  (`crates/engine/src/runtime/recovery.rs`) closes the run as `interrupted`
  ("daemon restart"), closes its tool calls (`restart_interrupted`), cancels
  waiting approvals (`prepared_capability_lost`), and releases the producer
  messages the run had claimed. Those messages then start a new run at once
  ([held sessions](held-sessions.md): "a run interrupted by a daemon restart
  resumes once").
- **A clean shutdown** (`cookie daemon restart --now`, an update's restart,
  `systemctl restart`) cancels the run (`CancelCause::Shutdown`) and records
  `cancelled`. That is not a user's stop, so the run streak breaks and
  nothing is held (`run_streak` in
  `crates/engine_store/src/events/state/reference.rs`).

Both ways have problems:

1. **The agent is never told.** When a released message starts a new run,
   that run sees cut-off tool calls with `restart_interrupted` errors, but
   nothing says the daemon restarted, or that its background calls, its
   subagents, and (for an ACP agent) its own shells and subagents are gone.
   It may wait for results that will never come, or redo work blindly.
2. **Whether it resumes depends on chance.** A session resumes only if
   something opens it and it had claimed producer messages. A run the user's
   own prompt started just stays interrupted. A session nobody opens is
   never repaired, so it is not resumed either.
3. **The user's queued messages are lost.** The TUI docs say it: "if ... the
   daemon restarts mid-run, the queue is cleared", and the text comes back
   only to a client that was connected when the run ended. After a crash,
   none was.
4. **The session list shows such a session as an ordinary finished
   session** (the user, 2026-12-08), with none of the marks a held session
   gets, so nothing tells the user that a restart cut it off.

## 2. Goals

1. A run a restart cut off, by crash or by clean shutdown, holds its
   session by default. Nothing starts a run until the user resumes.
2. The engine queues a **restart notice** that tells the agent what
   happened and what died. It goes with the next run, whether the user
   resumes or sends a message.
3. One **queue box** above the composer, in both clients, shows everything
   that came in for a session and has not reached the model yet: the
   user's steered and queued messages, and every producer message (the
   restart notice, subagent reports, background results, agent mail,
   cron, webhook, and plugin prompts, goal reminders). This holds for any
   session: running, held for any reason, or idle with a message about to
   start a run. It is not limited to restarts.
4. The session list shows these sessions as interrupted, with their own
   icon, without opening their logs.
5. A setting can resume them automatically on startup instead. A time
   window bounds which sessions the startup scan looks at, so a store with
   years of history costs no extra IO.

Non-goals: resuming a cut-off tool call or model stream exactly where it
stopped, and restarting killed background calls or subagents on the
agent's behalf. The agent decides what to redo.

## 3. The rule

A run **ended by a restart** is one that ends `interrupted` with reason
"daemon restart", or `cancelled` with cause `Shutdown`.

When a root run ends this way, its session is held with the new reason
`HeldReason::Restarted` and the engine queues a restart notice (section 4).
A crash records the hold during reconciliation. A clean shutdown records it
when it records the cancel, before the store closes, so the next daemon
finds the hold already in the log.

A root waiting between turns for a background call or subagent gets the
same hold and one notice, without rewriting the outcome of its last turn.
A root-only marker records when this wait began and is removed when it
ends. It survives a crash but never advertises a dead job as a live wait.
The notice for a lost wait is keyed by its marker, not a run ID. A root
that was both running and waiting gets only the run's notice.

While a session is held this way:

- No run starts on its own, and goal reminders stop, as for every hold.
- New producer messages follow the same rules as the `stopped` and
  `failing` holds (D3): plugins and runtimes are refused with
  `producer_rejected`, a cron fire is skipped (`session held`), and mail
  from any agent other than its parent is refused. Reports from its own
  subagents, delegations, and background calls are taken and wait, as for
  every hold.
- **Resume**, or any message the user sends, clears the hold and starts one
  run. That run carries the notice first, then the producer messages in
  arrival order, then the user's queued messages (section 5), then the
  composer's text, as one run.

A subagent whose run a restart cut off is interrupted, not held, and gets
no notice of its own (D7). A nested interruption report waits for the
intermediate parent’s next turn rather than starting one by itself. The
parent decides whether to wake its child, with
`send_message` or a `delegate_subagent` resume, and that message tells it
what happened.
Until then nothing else starts it (the user, 2026-12-15): a background
call's result, a report from its own subagents, or a sibling's mail waits
in its queue and goes with the run its parent's message (or the user's
input) starts.

A failure of the resumed run counts toward `[model_retry]
standard_retries`, as it does today. `interrupted` runs stay skipped in the
streak.

## 4. The restart notice

The notice is an engine-owned producer message (a new
`ProducerOwner::Restart`). It is recorded once per cut-off run or wait. Its
idempotency key comes from the run ID or wait marker so repeated recovery
does not duplicate it. Its body:

```text
<daemon_restarted at="2026-12-08T14:02:11Z" how="crash">
The cookie daemon restarted while you were working, and your last turn was
cut off; its unfinished tool calls returned `restart_interrupted`.
The restart also ended:
- background calls: bash `cargo nextest run -p engine` (job bg_7f3c),
  bash `python train.py --fold 2` (job bg_91aa)
- subagents: "parity sweep" (s_4be1), "renderer audit" (s_77d0); each
  reported to you as interrupted
Commands they detached with `setsid` may still be running; look before you
start one again.
Check what they left before you go on.
</daemon_restarted>
```

- `how` is `crash` (an `interrupted` run) or `shutdown` (a cancelled one).
- It names each killed background call by tool, the first line of its
  command or title, and its job ID. It names each killed subagent by title
  and handle. Each list stops at 10, with "and N more" (D5).
- For an ACP agent, one more line: "Your own process restarted too: shells,
  tasks, and subagents you ran yourself were stopped." The ACP agent's
  process is a child of the daemon's runtime and dies with it.
- With nothing killed, the "also ended" list is left out.
- Where background calls or an ACP agent's own commands were cut off, a
  line says that what they detached with `setsid` may still be running:
  with [job scopes](job-scopes.md), a restart kills a call's process group
  and leaves its detached jobs running (2026-12-12; the notice first said
  "Nothing of these is running now").

The notice is for the model. Clients show it as one row in the queue box
(section 5) and, once sent, as a folded notice row in the transcript, the
way goal reminders show.

## 5. The queue box

The queue box is the strip above the composer that today lists steered
(`⏳`) and queued (`⏭`) user messages on a running session. It becomes
general (D9): it lists **every input that came in for the session and has
not been sent to the model yet**, whatever the session's state.

**When it shows.** It shows whenever anything waits:

- **Running:** steered messages waiting for the next tool or completion
  boundary, queued messages waiting for the run to end, and producer
  messages that came in during the run and have not been admitted yet. For
  example, a subagent report that arrived mid-tool-call shows until the
  boundary steers it in.
- **Held, for any reason** (`stopped`, `failing`, `restarted`): every pending
  producer message and the user's queued messages. Today these wait
  invisibly, and only the session's line says what waits.
- **Idle:** a message that is about to start a run shows for the moment
  before the run claims it. A message a cron or retry backoff delays shows
  until the run starts, with the delay.

It empties as items are sent. An item leaves the box when the run that
admits it records it: steered in, claimed by a run, or consumed.

**Rows.** One row per item, styled the same way for every kind:

| Row | Label | Take back into the composer |
| --- | --- | --- |
| User, steered | the text, `⏳`, as today | Yes, as today |
| User, queued | the text, `⏭`, as today | Yes, as today |
| Restart notice | `↻ Daemon restarted · 2 background calls, 2 subagents ended` | No; dismissable (D6) |
| Subagent report | `↩ Report from "parity sweep" · interrupted` | No |
| Background result | `⚙ bash job_7f3c finished · exit 0` | No |
| Agent mail | `✉ From "worker 3"` and the first line | No |
| Cron, webhook, plugin, runtime | the source and the first line | No |
| Goal reminder | `◎ Goal reminder` | No |

- Rows show in the order the next run will send them. Discarding waiting
  producer messages from the box is left out for now (the user,
  2026-12-08).
- A row that is not the user's shows who sent it and opens its full body on
  click or Enter, read on demand. It cannot be taken back into the
  composer. Only the restart notice can be dismissed (D6).
- The strip keeps its limit of three rows plus `+N more`. On the web, `+N
  more` expands the list, and in the TUI it opens a picker.
- A held session's banner sits above the strip with **Resume**, as today,
  and says why it is held. For a restart it says *Interrupted by a daemon
  restart*. On the web, Resume takes the place of Send and Queue. In the
  TUI it is the banner's *resume*, or Enter in an empty composer.
- **The user's queued messages survive a restart** (D4). Today the queued
  lane is cleared when the run ends badly, and the text goes back only to a
  connected client. With a restart hold, queued messages stay queued,
  durably, and run after the notice. Steered messages the run never reached
  join the queue in submission order. A stop or a failure behaves as today.
- Dismissing the notice removes it from the box. The next run then goes
  without it, and the transcript records the dismissal.

**Where the rows come from.** The engine already folds both sources: the
pending producer messages (`goal_producer_projection`) and the user's
steered and queued lanes. A new live field, `SessionMeta.queue:
Vec<QueueItem>`, carries them in send order. Each item has its kind, its
source (client, subagent handle, job, cron, plugin), a one-line label, an
ID, and whether it can be taken back or dismissed. The field is updated
when an item arrives or leaves, so every connected client sees the same
box. `session.queue.read` returns one item's full body. The existing
pending-input notifications for the user's lanes fold into this one field,
so clients draw one list from one source.

## 6. The session list

A root whose journal entry says `running` while this daemon has no run of
it is shown as **interrupted**. The listing decides this from the journal
and the live set, without reading the log. Once adopted, the session's
real state (`held: restarted`) replaces that guess.

The icon is a distinct amber *interrupted* mark (Lucide `power`-off style
on the web, `↻` after the title in the TUI), not the `stopped` and
`failing` pause (D6). Its tooltip reads *Interrupted by a daemon restart ·
Resume to continue*. Interrupted sessions sort with the sessions at work,
as held ones do.

## 7. Configuration and the startup scan

```toml
[restart_recovery]
# Resume sessions a restart cut off as soon as the daemon is up, with the
# restart notice. Off: they wait for Resume or the user's next message.
auto_resume = false
# How far back the startup scan looks for sessions a restart cut off, by
# their last activity.
scan_window = "1d"
```

The **startup scan** runs once the daemon is ready, as a status task (see
[daemon startup](daemon-startup.md)) so that clients show its progress:

1. It reads the activity journals of the months the window covers. The
   current and previous months are already read for listing.
2. It picks the roots whose last journal line says `running` and whose
   `last_activity` falls inside the window, and the marked roots whose
   wait began or whose last activity falls inside it. It opens no
   unrelated tree's log.
3. It adopts each one. Adoption reconciles the session, records the
   `restarted` hold and the notice, and runs the delegation recovery it
   already schedules, which settles the tree's subagents.
4. With `auto_resume = true`, it then resumes each one, as a Resume would.
   It resumes every such session once per startup, all at once with no
   limit (the user, 2026-12-08).

Sessions outside the window are not touched at startup. Only stale running
roots are listed as interrupted (section 6). Both kinds are repaired on first open and stay
held whatever `auto_resume` says. A stale session is not resumed
automatically. With `auto_resume = false`, the scan still adopts the
sessions in the window, so their holds, their notices, and their
subagents' reports are in place before anyone looks.

A clean shutdown has already recorded its holds and notices, so for those
sessions the scan only resumes them when `auto_resume` is on.

`scan_window` takes the duration form the other duration settings use. `0`
turns the scan off: everything is repaired on first open, and nothing is
resumed automatically.

## 8. Protocols, history, and tests

- **Client protocol (major, 3.0.0; see section 10):** `HeldReason::Restarted { how, background_calls,
  subagents }` (an open enum, so older clients show "held");
  `ProducerOwner::Restart`; `SessionMeta.queue` and `session.queue.read`
  (section 5); notice dismissal on `session.queue.dismiss`; the listing's interrupted state as
  `SessionMeta.held` set to `restarted` with `how: unknown` before
  adoption.
- **Plugin protocol (major, 3.0.0):** the same event shapes.
- **History:** additive events (`automatic_runs_held` with the new reason,
  and the notice as a producer message), so the history format does not
  change. Queued messages survive by keeping the existing queued-input
  records past the run's end, with no new event (the user, 2026-12-08).
- **Configuration:** `[restart_recovery]`, applied on reload. The scan reads
  it at startup.
- **Docs:** `sessions/held.md`, `clients/tui.md` (the "queue is cleared"
  paragraph), `clients/web.md`, `engine/configuration.md`, a new
  `engine/restart_recovery.md`, `reference/events.md`, `reference/protocol.md`.

Tests (engine, with a scratch store that is dropped mid-run in place of a
crash, and with `shutdown()` for the clean path):

- Each ending way holds with `restarted`, queues one notice, and starts no
  run. Reconciling twice still leaves one notice.
- The notice names the killed background calls and subagents, and adds the
  ACP line for an ACP session.
- Resume and a plain message each start one run carrying, in order, the
  notice, the producer messages, the queued messages, and the text.
- Queued and unreached steered messages survive a crash and a clean
  shutdown. A stop and a failure behave as before.
- Into a restart-held session, a cron fire is skipped and agent mail and a
  plugin message are refused, as for a `stopped` hold. A report from its own
  subagent is taken and waits.
- The scan adopts running or marked waiting roots inside the window and
  opens no unrelated tree, counted by a test hook on log opens. `auto_resume = true` resumes
  exactly those sessions, once. With `scan_window = "0"`, nothing is
  touched.
- The listing shows a `running` journal entry without a live run as
  interrupted.
- `SessionMeta.queue`, in send order, for each state: a running session
  with a steered message, a queued message, and a subagent report that
  arrived mid-tool-call; a `stopped` hold and a `failing` hold with a
  pending report and a queued message; a restart hold with the notice. An
  item leaves the queue when the run admits it. Two clients see the same
  queue. Only user items can be taken back, and only the notice can be
  dismissed.
- A subagent cut off by the restart is not held and gets no notice, and
  the parent's notice names it.

Phases:

- **Phase 0:** reproduce today's behaviour with a scratch daemon killed
  mid-run and restarted with `--now`, as a baseline for the tests.
- **Phase 1:** the engine and the config: hold, notice, durable queue, scan,
  auto-resume, and the protocols.
- **Phase 2:** the general queue box (`SessionMeta.queue`) in the engine
  and both clients, for every session state; then the restart banner, icon,
  and dismissal.
- **Phase 3:** the docs.

## 9. Decisions

Decided by the user on 2026-12-08.

| # | Question | Decision |
| --- | --- | --- |
| D1 | Names and defaults | `[restart_recovery] auto_resume = false`, `scan_window = "1d"` |
| D2 | Does a clean shutdown's cancel count as a restart, like a crash? | Yes: same hold and notice, `how = "shutdown"` |
| D3 | Does a restart hold refuse new producer messages like other holds? | Yes: refused like the other holds (cron skipped, mail and plugins refused); its own subagents' reports wait |
| D4 | Do the user's queued and unreached steered messages survive the restart, in the box? | Yes, by keeping the existing queued-input records |
| D5 | How much the notice names | Each killed background call and subagent, up to 10 per kind |
| D6 | Can the notice be dismissed, and does it get its own icon? | Dismissable; a distinct amber *interrupted* icon, not the pause |
| D7 | Are subagents cut off by the restart held, with notices of their own? | No: the parent's notice names them, and the parent decides |
| D8 | With `auto_resume = true`, are sessions outside the window resumed when first opened? | No: they stay held |
| D9 | Scope of the queue box | Every session, running or held for any reason, lists every input not yet sent to the model, the user's and the producers' alike |
| D10 | How many sessions auto-resume at once | All of them, no limit |
| D11 | Discarding waiting producer messages from the box | Left out for now; only the restart notice can be dismissed |

## 10. Implementation notes (phase 1)

Where the implementation differs from the text above, this section wins.

- **Client and plugin protocol 3.0.0, not a minor** (the user, 2026-12-08).
  `ProducerOwner` was a closed enum, and a reader fails on an event whose
  known kind holds a value it cannot read, so adding `restart` breaks every
  2.x client and plugin: the compatibility checker requires a major. The
  user chose the major and, in the same bump, made `ProducerOwner` open: a
  kind a reader does not know reads as `ProducerOwner::Unknown` (a
  `#[serde(other)]` variant, left out of the schema, which carries
  `x-open`), so later owner kinds are minor changes. The wire fields keep
  their type rather than becoming `Open<ProducerOwner>`, since no reader
  passes an owner on that it could not write back; the engine never writes
  `unknown`. The 1.38.0 changelog entry, which said older clients read
  `acp_agent` as an unknown payload, is corrected.

- **Phase 0** (two engine tests on the unchanged tree, in place of a
  scratch daemon; a store left mid-run for the crash, `shutdown()` for the
  clean path). After a **crash**, the list showed the root `running` until
  it was opened. Adopting it appended `run_finished` `interrupted` ("daemon
  restart", origin `engine:recovery`) and held nothing. The fold voided the
  queued message with no event, and the steered message the run never
  reached was lost. After a **clean shutdown** mid-run, the run ended
  `cancelled` under `engine:model-loop` and nothing was held. The queued
  and steered messages were gone, and the list showed `cancelled`. On
  adoption the producer claims were released, and the report the run had
  claimed and one that arrived during it started a new run at once, which
  completed without the user's messages.
- **How a restart's end is told apart.** A crash's run ends `interrupted`
  with reason `daemon restart`, as before. A clean shutdown's cancel is now
  recorded under the origin `engine:shutdown` (it was `engine:model-loop`),
  so no event gains a field. `cookie_agent_protocol::restart_end(origin,
  outcome)` is the one test every reader uses: the queue fold, the run
  streak, the engine, and `client_state`.
- **Where the hold is recorded.** A clean shutdown records the hold and the
  notice right after the cancel, on the session's actor, before the store
  closes. A crash records them when adoption reconciles the dead run. That
  step also repairs a clean shutdown whose hold failed to land, since it
  checks the latest run's end and the notice's idempotency key
  (`restart:<run ID>`), not how it got there.
- **Shutdown cancels runs before it closes admission.** Before, it closed
  admission first. A run that called into admission in between then failed
  while it was not yet cancelled, so its end went through the closed
  admission path and was lost, and the next start repaired it as a crash.
  Now every active run is cancelled first, then once more after the
  admission tasks stop.
- **The notice's wording.** The shutdown variant says the turn's unfinished
  tool calls "were interrupted", since a clean shutdown cancels them rather
  than returning `restart_interrupted`. The subagent line leaves out "each
  reported to you as interrupted", which the engine cannot promise for every
  ending. With nothing killed it ends with "Check where you left off before
  you go on." The background calls named are those whose job the cut-off
  run's history left open since the previous restart, read from the log.
  Subagents are the children still running in their log, or whose latest
  run a restart ended since the parent's run started.
- **One run, in order.** Producer messages are admitted with the notice
  sorted first. The carried input then follows as one `user_input_submitted`
  per message, under the origin of the client that sent it, in the order
  they were sent (queued and steered interleaved by sequence number). The
  composer's text comes last. A run a producer starts (Resume) takes the
  carried input too.
- **Carrying the queue.** `QueuedInputs` gains a `carried` flag (serde
  default, so older state files read): a restart's end keeps the entries,
  and the next `run_started` takes all of them whatever its
  `client_run_id`. The steered inputs the run never reached are the run
  fold's pending `user_input_admitted` records, kept on the latest run as
  `carried`. The state file version rose to 16. `client_state` does the
  same for the composer rows, so clients neither void nor restore them.
  While the queue is carried, it does not drain on its own.
- **A subagent's carried input** is not held, as D7 says, and starts no run
  on its own: it goes with the run its parent wakes it to. So does every
  producer message on a subagent whose latest run the restart cut off: only
  its parent's mail wakes it (fixed 2026-12-15, after a background result
  pending at the restart woke a worker, which then woke its sibling).
- **The run streak.** A restart's hold and the resume that clears it keep
  the failure count from before them, and the ended run counts neither way,
  so a failure of the resumed run counts on from there. Any submitted user
  input still starts the count over, the carried input included.
- **The listing's guess** lives in `SessionStore::for_clients`, which every
  list and session read passes through: a root whose entry says `running`
  and that this process does not own.
- **The scan** (`Engine::spawn_restart_scan`, started by `cookie daemon`
  once it is ready) reads the journals of every month from the window's
  start onward, not only the two the list keeps. Besides the `running`
  roots it adopts, it collects the roots in the window whose entry is held
  `restarted`, which a clean shutdown left, so that `auto_resume` resumes
  those too. Resumes run concurrently with no limit (D10). The scan reads
  `[restart_recovery]` once per start.
- **Dismissal.** `session.queue.dismiss { session, message }` →
  `{ dismissed }`. It records `producer_message_discarded` under the
  client's origin. It answers `dismissed: false` for a notice already
  admitted, claimed, or discarded, and refuses any other message with
  "only the restart notice can be dismissed". The hold stays.
- **Not in phase 1:** `SessionMeta.queue`, `session.queue.read`, and every
  client change beyond the held reason's label and the carried composer
  rows (the banner, the icon, the dismiss control). These are phase 2.

## 11. Implementation notes (phase 2)

Where the implementation differs from the text above, this section wins.

- **Client protocol 3.1.0, a minor.** It adds `SessionMeta.queue` and
  `session.queue.read`. The plugin protocol carries no `SessionMeta` and
  stays 3.0.0.
- **The names** follow the naming rules' "one concept, one name":
  - a `QueueItem`'s label is `title` (at most 96 characters);
  - when it goes in is `mode` (`steer`, `queue`), the same values as
    `session.submit_input`;
  - its kind is the open enum `kind`;
  - the user's item is named by `seq` (what `session.recall_input` takes),
    a producer's by `message` (what `session.queue.read` and
    `session.queue.dismiss` take);
  - who sent it is `origin` or `producer_owner`, as on events;
  - the flags are `take_back` and `dismiss`, and the delay is
    `delayed_until`.
- **Where the queue is made.** `SessionStore::for_clients` builds it from
  the loaded log's fold (`engine_store::session::queue`), so every list,
  read, and `sessions.changed` `upserted` carries the same list. An append
  that changes it announces the session, compared against the list last
  reported. It is live state: a session whose log the daemon has not
  loaded lists an empty queue, so the session list shows none until the
  session is opened, which loads it.
- **The order** is the one section 5 asks for:
  1. the restart notice;
  2. while a run goes, the user's and the producers' steered items by
     seq; with no run going, every producer message and the user's
     messages admitted outside a run, by seq;
  3. while a run goes, the producers' queue-mode messages;
  4. the user's queued messages and the steered ones a restart carried
     over, by seq.

  A producer message leaves the queue when a run admits or claims it, or
  when it is consumed or dismissed. A steered message leaves when the run
  submits it.
- **Take-back.** The steered messages a restart carried over cannot be
  taken back (`take_back` false): `session.recall_input` reaches only the
  running run's steers and the queued lane.
- **The delay** is the producer wake's backoff: the retry delay after
  failed runs, and an ACP wake after failures. A cron job delays nothing in
  the queue, because its fire is accepted when it happens.
- **`session.queue.read`** reads producer messages only, which the queue
  shows by title. The user's own text comes back whole with a take-back.
- **The restart notice's description** says what the restart ended
  (`Daemon restarted · 2 background calls, 1 subagent ended`), which makes
  it its row's title.
- **No pending-input notifications existed to fold.** The clients drew
  their strips from the events (`user_input_admitted`,
  `user_input_queued`, the recalls, and the producer events). Those events
  stay, because the transcript and the history need them. What the clients
  no longer use is their own fold of the pending lanes for the strip: the
  TUI still reads it for the status line's count. At the next major, the
  shared `client_state` lane folds (`pending_inputs`, `queued_inputs`) are
  a candidate for removal, with that use moved to the queue.
- **The TUI** opens the full body in the goal-detail panel's read-only
  view and lists every item in a panel that `+N more` opens, also reachable
  as `/queue` (alias `/pending`). There, Enter opens or takes back an item
  and `d` dismisses the notice. A row is the client's own when its origin
  is the connection's, the rule the composer's restore uses. The `↻` mark
  also shows in the delegation tree.
- **The web** reads a delegated session's queue from the latest
  `sessions.changed` upsert for the viewed tree. It opens the full body in
  a sheet rendered as markdown; the notice's sheet has Dismiss too. Rows
  with `delayed_until` count down to the start, and the same power-off mark
  shows in the tree rows. The opened body is the producer's text as the
  model gets it, wrapper included (`<subagent_report …>`).
- **Sorting** needed no change: both clients already sort every held
  session, restart holds and the listing's guess included, with the
  sessions at work.

## 12. A deleted agent (2026-12-22)

[Session settings](session-setup.md#7-a-deleted-agent) section 7 adds a
held reason that no log records, `agent_missing { agent }`. A root whose
agent was deleted queues its input in the queue box as a held session's
does; a pick of another agent resumes a restart's hold as Resume does,
carried entries included, while the agent coming back only clears
`agent_missing` and leaves the restart's hold to its Resume. A run a
restart cut off ends `interrupted` for a root, as here, and `failed`, with
the deletion as its reason, for a subagent, whose parent is told it
failed. The banner names the agent; a root's offers the agent picker in
place of Resume.
