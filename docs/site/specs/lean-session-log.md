# Lean session logs: history format 8

Status: implemented (2026-12-14). Approved by the user on 2026-12-14 via the UX
review (`ux-review-2026-12-12`, lean log format). History format 8; no client,
plugin or runtime protocol changes.

## 1. Problem

A session log stores the same bytes several times. Measured on a copy of a
137 MB ChatGPT subagent log (`01a2517c`, recorded 2026-12-07..12):

- a tool call's arguments 4–5 times: the provider's native replay (6.3 MB), the
  normalized turn content (11.5 MB), `tool_call_started.presentation` (arguments
  5.0, title 2.5, primary argument 2.4, preview 0.6 MB), and the approval
  request's `operation.resources` and evaluation traces (5.8 MB);
- the reviewer's evaluations twice, byte for byte, in `approval_requested`'s
  `request.evaluations` and `approval_step`'s `step.decision.evaluations` (5.5 MB
  each);
- the envelope's `session_id` on every line (3.6 MB), constant per file, and
  `engine_version` (1.7 MB), constant across a run.

## 2. Design

Everything below is a storage encoding: a reader restores each record whole
before it types it, so memory, clients, plugins, model replay, compaction and the
approval reviewer see the same records as before, and nothing on the wire
changes.

### 2.1 Envelope

- `engine_version` is written on `session_created` and `run_started` only: the
  records after one were written by the build it names. The field was already
  optional, so this applies to every format (it shipped first, in its own
  commit) and older builds read it.
- `session_id` is left out of every line of a format-8 log but the first: the
  file names its session. Readers take it from the first line, or from the log
  they were asked to read.
- `run_id`, `origin`, `timestamp`, `seq` and `skippable` stay as they are.

### 2.2 References (`same_as`)

A payload may carry a `same_as` list; each entry restores one value, in order,
before the payload is typed:

```json
{"at": "/presentation/title", "from": "/presentation/primary_argument",
 "before": "Run `", "after": "`"}
{"at": "/request/operation/resources/0/boundary/prefix",
 "seq": 18, "back": 1650, "from": "/presentation/primary_argument"}
{"at": "/step/decision/evaluations", "seq": 20, "back": 1083,
 "from": "/request/evaluations"}
```

- `at` is a JSON pointer into this payload, naming a member of an object;
  `from` a pointer into this payload (no `seq`) or into the payload of the log's
  record `seq`, as read (its own references restored), whose line starts `back`
  bytes before this line's.
- `range` (two byte offsets) copies part of a string; `before` and `after` are
  literal text around what is copied. Without any of the three the value is
  copied whole, whatever its type.

What the writer refers to:

1. **A tool call's title and primary argument** (`tool_call_started`) to the
   call's own presentation arguments, and the title to the primary argument:
   the presentation keeps its arguments and the rest is derived when read.
   A diff preview is computed from the file as it was when the call was
   prepared, so it is not derivable and stays.
2. **An approval request's copies of the call** (`approval_requested`): any
   string in `request` that holds, or is held in, the primary argument or an
   argument of the call's `tool_call_started` (the command prefix of a `bash`
   resource, an evaluation trace's `normalized_resource`).
3. **The reviewer's evaluations** (`approval_step` of kind `evaluated`) to the
   request's when they are equal.

The writer looks for copies among the strings it has at hand, and stores a
reference only when its entry is shorter than what it replaces: nothing here
depends on what a tool does, and an exact copy is restored exactly. The provider's
native replay and the normalized turn content (`model_turn_committed`) keep
their own copies, as approved.

### 2.3 What a reader is guaranteed to find (the hard requirement)

**A record refers only to an earlier record of the same log that was still
open when it was written**: a tool call's start before the call ended, an
approval's request before it was finalized. The writer keeps those open
records (it lets go of each when its end record is written, of all of them at a
revert or a failed write, and never refers from a log whose layout it does not
know, such as one not yet written). So:

- **A reader from the start** (the loader, the streaming fold, a whole read)
  keeps the open records as it goes and never seeks.
- **A reader that starts later** (a window opened from `state.json`, a pass for
  an older page, a view cache's tail, a fork's copy) finds a record it did not
  read with **one seek**: `back` bytes before the referring line, whose `seq`
  must be the one named. A state-file open hands the open records it read before
  its snapshot to the tail it reads after it. No reader scans the file.
- A reference that does not resolve (its line gone, or another record there)
  makes its record unreadable, like a missing blob: it is skipped with a
  diagnostic and taints the session, never read short.
- A fork copies lines as they are; a line it copies after one it had to write
  again gets its `back` offsets recomputed for the new file. A revert cuts after
  a record, and references only point back, so what stays resolves.

Tests assert this: a reader from every line of a log reads it as a reader from
the start does, with at most one seek per record named
(`events::lean::tests`); the forever-sessions checks of a state file and tail
against a whole parse at every turn boundary of the golden logs, now recorded
in format 8 (`history/8/`), and the synthetic logs, which write lean records,
cover windows, pinned records and paging across page boundaries.

## 3. Compatibility

- **History format 8.** A format-8 log names its format on `session_created`,
  so builds of format 7 refuse it with `session_requires_newer_engine` instead
  of misreading it.
- **Format-7 logs are not converted.** Every format-7 record is one format 8
  reads as it is, so a format-8 build opens and appends to a format-7 log
  without rewriting it, and keeps writing format-7 records to it (the whole
  envelope, no references), which builds of format 7 still read. The store's
  `layout.json` stays at format 7, and no startup conversion, `.bak` backups or
  artifact-ownership rebuild happens. `is_current_history_format` (7 and 8)
  replaces the equality checks: state files, view caches and child-recovery
  records of format 7 stay valid.
- Logs older than format 7 convert as before; `v7_to_v8` is the identity, so
  they end in format 8 with whole envelopes, and what is appended afterwards is
  lean.
- New sessions, subagents and reviewer logs are created in format 8.
- Only lines of logs created from now on, and appends to converted ones, are
  lean. Existing large logs stay as they are until they are archived
  ([large sessions](large-sessions.md) §3), which packs them losslessly as they
  are.

A later converter reads format-8 lines as JSON with their references (it may
restore them through `events::lean`) and must keep `back` offsets true for the
file it writes.

## 4. Decisions

Approved by the user on 2026-12-14 via the UX review:

1. Tool arguments once, beside the provider's and the normalized copies;
   presentation title and primary argument derived when read; approval requests
   refer to their tool call.
2. Reviewer evaluations stored once.
3. Envelope: `session_id` implied by the file, `engine_version` only at run
   start; `run_id`, `origin`, `timestamp`, `seq` kept.
4. Not included: replay decisions (stored only on failures since `7736d75eb`).
5. Old logs stay readable as they are; no store-wide rewrite.

Choices made while implementing:

- References are generic JSON-pointer copies the writer finds, not per-tool
  derivations, so no tool, MCP server or ACP agent has to be asked again when a
  log is read, and a presentation a newer build would word differently still
  reads back as it was stored.
- `back` offsets rather than a lookup through the line index: the line index
  keeps only sparse marks before a window, and a byte offset is one seek from
  any reader, including a pass that holds no lock of the log.
- `engine_version` stays on `session_created` as well as `run_started`, so a
  log written before its first run still names its build.

## 5. Measurements

On a copy of a 137 MB subagent log (68,677 records), rewritten in
format 8 by the ignored `measure_a_lean_copy` test, release build, on a loaded
machine (load average about 47, so read the times as ±10%):

| | Format 7 (as stored) | Format 8 |
|---|---|---|
| File size | 137,131,880 B | 115,629,492 B (−15.7%) |
| Read-only open (best of three) | 4.1 s | 4.5 s |
| Resident memory after open (VmRSS / peak) | 592 MB / 771 MB | 590 MB / 750 MB |
| Client tail window | 0.5–0.7 s | 0.5–0.7 s |
| Older page (median / max of 40) | 0.53 s / 0.7 s | 0.54 s / 0.7 s |

Of the 21.5 MB saved, the envelope gives 5.3 MB (`session_id` 3.6 MB,
`engine_version` 1.7 MB) and references the rest; without the envelope change the
copy is 117.3 MB. Before the change the largest repeated parts were
`approval_requested.request` (14.4 MB), `tool_call_started.presentation`
(11.5 MB) and `approval_step.step` (6.8 MB).

A whole open is 5–10% slower: the 14,000 lines that refer take the slow
`Value` path. Memory is unchanged because the records are whole once read;
paging is unchanged because a pass seeks at most once per still-open record at
its start. The size win belongs to logs written in format 8: an existing log
shrinks only when something rewrites it (an archive, section 3).

## 6. Implementation notes

- `crates/engine_store/src/events/lean.rs`: `encode` (writer), `restore` and
  `Resolve`/`FileResolver` (reader), `Referents` (open records), `rebase`
  (fork).
- `stored_line` takes the writer's open records and the line's start;
  `LineReader` takes each line's start and keeps the open records;
  `FileRange` names the session and whether the log is lean.
- `HISTORY_FORMAT` 8, `OLDEST_CURRENT_HISTORY_FORMAT` 7,
  `LEAN_HISTORY_FORMAT` 8 and `is_current_history_format` in
  `cookie_agent_protocol`.
