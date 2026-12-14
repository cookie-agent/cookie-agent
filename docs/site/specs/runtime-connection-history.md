# Runtime connection history: a dial-in runtime that keeps reconnecting is seen

Status: **implemented** (2026-12-14; client protocol 4.4.0). From the UX
review of 2026-12-12 (session logs, open bugs), approved by the user on
2026-12-13.

## 1. Problem

Between 2026-11-01 and 2026-12-14 the daemon refused a runtime dialing in
as `yunhao_sff` 324 times with "runtime `yunhao_sff` is already connected".
They came one to three at a time: each time the runtime's connection
dropped without a close, it dialed again while the daemon still held the
old socket, was refused until the daemon found the old one dead, and then
got in. So the machine's connection kept dropping, over a hundred times,
and nothing but the daemon's journal said so: the Machines view showed it
connected, and the journal logged every refusal.

## 2. Design

- The daemon counts, per dial-in runtime and since it started, the
  connections it accepted and the refusals of a runtime dialing in under
  the ID (already connected, still being accepted, failed to initialize),
  and keeps the latest refusal or dropped connection with its time.
- `runtime.list`'s `RuntimeListing` carries them as the optional
  `connection_history { connections, refused, last_problem { at, reason } }`;
  other runtimes, and a dial-in runtime with neither yet, have none. A
  session's own runtime list (guests) leaves it out, as it leaves out
  `message`: reasons can name hosts.
- Clients show it once the runtime reconnected or was refused: the web's
  Machines view as a note under the runtime's status line ("reconnected
  37 times, refused 3 times since the daemon started; last: …"), the TUI's
  machines list as a `↻ N` mark on the runtime's row (reconnects plus
  refusals) and the same note in its details.
- The journal logs a repeating refusal once, then at most once a minute
  with how many came since; the counts above are complete.

## 3. Decisions

Approved by the user on 2026-12-13 via the UX review ("one dial-in runtime
reconnected in a loop, and nothing showed it in the UI"). Choices made
while implementing:

- Counts are since the daemon started, kept in memory: a restart starts
  them again, which matches what they are for (a connection dropping now).
- The note shows from the first reconnect or refusal, with no threshold,
  in the existing status-line style rather than a new chip.

## 4. Implementation notes

- Protocol: `ConnectionHistory`, `ConnectionProblem`,
  `RuntimeListing.connection_history`; client protocol 4.4.0.
- Engine: `DialInTemplate` keeps the history (`refused`, counted in
  `claim` and on a failed initialize; connections in `connect`; drops in
  `disconnected`); `Engine::runtime_connection_history`.
- Server: `runtimes_list` fills it; `log_dial_in_refusal` rate-limits the
  journal.
- Clients: `cookie_agent_client_state::runtimes::connection_history_note`;
  the web's `views/machines.rs`; the TUI's `management/runtimes.rs`.
