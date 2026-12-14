# Send feedback: a sent message stays visible until the daemon records it

Status: **implemented** (2026-12-14; client protocol 4.2.0, plugin protocol
4.1.0). The design is the UX review of 2026-12-12 (send path, findings 1–5
and 36), approved by the user on 2026-12-13 with its previews.

## 1. Problem

Both clients emptied the composer the moment Enter was pressed and showed
nothing of the message until the daemon broadcast `user_input_submitted`.
For a message that starts a run, the daemon records it as the last step of
run setup, after runtimes start, MCP servers settle, plugin hooks answer,
AGENTS.md is read, and the memory snapshot is taken: up to tens of seconds
when the daemon was slow (about 50 s during the write stalls of
2026-12-12). Meanwhile:

- the message was nowhere on screen, and a second message typed "to check"
  vanished the same way and was steered into the first's run;
- a connection lost before the answer put the text back as "not sent",
  although the daemon went on to run it; sending it again ran it twice,
  because every send made a new key and a steer had no key at all;
- reloading the web page during the gap lost the message for good;
- a send had no time limit: a daemon that never answered left the TUI
  waiting forever, and its first message of a new session froze the whole
  TUI inside the key handler;
- a failure was a 5 s grey tip, or in the TUI text "kept for its session"
  that evicting the session could drop.

## 2. Design

### 2.1 One key per message (protocol)

`session.submit_input`'s `client_run_id` is the message's key in every mode.
A client chooses it once per message and reuses it for every retry: after a
lost answer, a reconnect, a reload, or the user's Retry.

The daemon resolves a submission whose key it has seen to what the first
did, and records nothing:

- a run the key started that is still setting up, or that recorded the
  input: `started` with that run;
- a queue entry the key made: `queued` with its seq;
- a steer the key was admitted as: `steered` with its run and seq. The
  daemon remembers its latest 256 keyed steers since it started; the other
  two come from the session's projection.

The check runs again inside each serialized step (the steer's actor
command, the queue's, the start's reservation), so two copies of one
message racing each other still record it once.

`user_input_submitted` and `user_input_admitted` gain an optional
`client_input_id`: the key of the client that submitted the input. A client
matches the message it shows as sending to this record, also when it reads
the record in a replay after a reconnect. History additions are additive:
older logs have no key, and older readers ignore it.

### 2.2 What the start waits on (protocol)

A step of preparing a client's run that takes longer than 300 ms publishes
the live-only, runless `run_preparing` (`client_run_id`, open `stage`):
`waiting_for_session` (a compaction or another start holds the session),
`starting_runtime` (`runtime`), `connecting_mcp`, `running_plugins`, or
`reading_instructions`. A quick setup publishes nothing. It is never stored
and never replayed to a later subscriber.

### 2.3 The outbox (`client_state`)

`StateStore::outbox` holds the messages this client sent that their session
has not recorded, beside the session projections rather than in them, so
evicting a session never drops one. Each entry has its key, session (none
while the session is being created), input, mode, and state:
`creating`, `sending`, `offline`, `answered`, or `failed { reason }`.

- The reducer notes per session what each key's records say
  (`SessionState::input_keys`): a run started under it, its input
  recorded (submitted, admitted, or queued), or its run ended without it.
  `Outbox::settle` then drops recorded entries, and fails entries whose run
  ended first ("its run ended before it took the message").
- `run_preparing` sets the entry's stage.
- `Outgoing::phase` gives what to show from the state and age: *sending*
  (under 1.5 s), *waiting* (to 10 s), *slow* (past 10 s), *preparing* with
  the daemon's stage, *offline*, or *failed*.
- `Outbox::expire` is the send's time limit: an entry nothing was heard of
  (no answer, no stage) for 30 s becomes *failed* ("the daemon didn't answer
  in 30 s"). Retrying it reuses the key, so a daemon that got it after all
  answers with what it did, and a record that arrives later still replaces
  the entry.
- A session with entries is not settled, so a client does not let go of it
  while a message is on its way.

### 2.4 Web

- The message shows at once as a pending bubble at the end of the
  transcript, dimmed, with its state line: *Sending…*, *Waiting for the
  daemon · 4 s*, the daemon's stage (*Starting runtime box… · 9 s*),
  *Will send when reconnected · Edit · Discard*, or *Not sent: why · Retry ·
  Edit · Discard*. Retry resends with the same key; Edit puts the text back
  in the composer (replacing nothing the user typed since: it is appended);
  Discard drops it. The record replaces the bubble.
- A start that is on its way shows the turn's "working…" at once.
- A session with unsent messages gets a "N unsent" badge on its sidebar row.
- The outbox is kept in `sessionStorage` (`cookie.outbox`), and a reload
  shows the entries again and resends them with their keys.
- A message sent without a connection waits in the outbox and goes out when
  the page reconnects, as do messages whose answer a closed connection lost.
- The visibility check after a tab returns (5 s probe) waits up to 30 s
  more before it drops the connection while a message waits for its answer:
  a busy daemon is not a dead one. A redial would no longer lose the message
  anyway: it goes out again with its key.

### 2.5 TUI

- The same pending message as a dimmed *You* block after the transcript's
  last row, whose last line says where it is: `⇡ sending… 2s`, `⇡ creating
  session… 1s`, the daemon's stage, `⇡ daemon slow — still waiting 14s · esc
  to take back`, `⇡ not connected — sends when the daemon is back · e edit`,
  or `✗ not sent — why · r retry · e edit`. *r retry* and *e edit* are click
  targets with hover. Esc in an empty composer takes a slow message back
  into the composer; `r` and `e` in an empty composer retry or edit the
  newest message not sent (with text in the composer they are typed).
- The first message of a new session no longer awaits `session.create`
  inside the key handler: the block shows `creating session…` at once and
  the composer keeps taking input, which becomes the new session's draft.
  More messages sent meanwhile wait for the same session. A failed creation
  leaves the not-sent block, whose retry asks for the session again.
- Requests the TUI awaited inside key handling run in the background:
  `session.create` for a message, the session picker's scope (Ctrl+A) and
  older sessions (Ctrl+O), compaction, a skill's `skills.get`, the skills
  step's list and switches. The skills step opens at once and fills as the
  list arrives; with no session yet it lists the skills the daemon offers
  without one instead of creating a session to ask.
- A reconnect sends again what the old connection left unsent or
  unanswered, with its keys.
- Unsent text parked for a session the user is not viewing lives in the
  store beside the projections (`StateStore::park_voided_input`), not in
  the session's projection, so evicting the session keeps it.

## 3. Decisions

Approved by the user on 2026-12-13 via the UX review, with the previews
web #1, #5 and TUI #1/#4, #36.

Choices made while implementing, within that approval:

- The key is the existing `client_run_id`; no second id on the wire.
- The daemon records the user's message right after `run_started`, before
  the run's context (AGENTS.md, memory, refresh notices, hook messages), and
  answers `session.submit_input` as soon as it is recorded: the start is
  admitted then (2026-12-14, the deferred part of the UX review's send path,
  approved by the user 2026-12-13). Earlier the message came last in setup
  and the answer after it. What the model reads keeps its order: it reads
  the message where the loop applies it (`user_input_applied`), after that
  context, as before; input a restart carried over is still submitted
  before the user's. A setup step after the record that fails ends the run
  as failed; the client hears it from the run, not the answer, and a daemon
  stopped meanwhile carries the input over as any interrupted run's.
  Waiting for a compaction or another start to release the session comes
  before the start is admitted, so the answer still waits for it, with its
  `run_preparing` stage. A delegate admission still answers after the whole
  setup, as its parent records the child's run from it.
- A promoted steer's `user_input_submitted` and input a restart carried
  over carry no key: the admission already did.
- The time limit counts from the last sign of the daemon (the send or a
  stage), so a long but visible setup does not read as lost.
- In the TUI, `r` and `e` act only while the composer is empty, so typing a
  message that starts with either letter still works once text is there.
  Esc takes back only a message in its slow phase, the one whose line
  offers it.
- The TUI's bar says *⇡ sending* while a message of the viewed session is
  on its way and *daemon slow* (in the warning colour) once one passes the
  slow mark, after the daemon's address; the composer's bottom border
  counts its messages not sent ("1 message not sent", in the error colour)
  (2026-12-14).
- A file attached in a TUI new-session draft no longer waits for
  `session.create` in the key handler: its chip shows at once, the session
  is created in the background (the same creation a message waiting for it
  shares), and the file goes up once it exists. A failed creation drops
  the waiting chips with the error.

## 4. Implementation notes

- Protocol: `EventPayload::RunPreparing`, `RunPreparingStage`,
  `client_input_id` on the two input events; client protocol 4.2.0,
  plugin protocol 4.1.0.
- Engine: `Engine::submitted_input`, `steer_input`, `recent_steers`,
  `Engine::preparing` around each setup step of `start_run_direct`, and
  `prepare_session_runtimes` (one stage per runtime). `start_run_direct`
  takes an `admitted` sender it signals once the input is recorded; the
  session actor's `Start` answers from it for a client's start.
- Clients: `cookie_agent_client_state::outbox`; the web's
  `workspace/outbox.rs` and `views/outbox.rs`; the TUI's `app/outbox.rs`
  and `transcript/outgoing.rs`.
