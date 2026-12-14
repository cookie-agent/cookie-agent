# Reading every stream, and listing background calls

Status: **implemented** (2026-12-08).
The user's decisions are in [section 8](#8-decisions).

Builds on [tool output streams](tool-output-streams.md),
[live tool output](live-tool-output.md), and
[background tool calls](background-tools.md).

## 1. Problem

Some tools write several named streams, such as `bash`'s `stdout` and
`stderr`. Reading or copying that output without naming a stream fails or
returns the wrong thing:

1. **A job ID with a window but no `stream`.** `read_artifact(artifact=
   "job_…", offset=-50)` fails with `name a stream of job …: stdout, stderr`
   (`read_page_blocking`, `crates/engine/src/runtime/output_capture.rs`).
   The read the model most often wants, "the end of everything", takes two
   calls.
2. **A stream list's digest with no `stream`.** `target_digest`
   (`crates/engine/src/runtime/artifacts/reads.rs`) opens the stream list
   only when it is given a stream. Without one, the read pages the stream
   list's own JSON as numbered lines, and `transfer` copies that JSON.
   Truncation hints always pair the digest with a stream, so this happens
   when the model leaves `stream` out.
3. **A stream that fit its preview is never stored.** A stream is stored
   only when the result cut it (`truncated && channel.file.is_some()` in
   `OutputCapture`'s finish). When stdout is cut and stderr is short, the
   stream list has no blob for stderr, so nothing can read or copy the
   output in full.
4. **The model cannot find its background calls again.** It learns a job ID
   only from the result that moved the call to the background. After
   compaction or an agent switch, that result may be gone, and the model
   cannot read or stop a call it no longer knows about. Clients already
   have this list (`session.background.list`, from
   `Engine::background_calls`); the model does not.

## 2. Storing every stream

When a call's output is kept as a stream list, every stream of the call is
stored, including one that fit its preview. Output whose streams all fit
the result is still stored nowhere: the result already holds all of it, and
there is no digest to read or copy.

A stream that fit holds all of its content in its preview, so when a
capture finishes with any stream stored, it also stores each stream that fit
from that preview (`ArtifactRouter::retain`). Nothing changes while the call
runs. Every new stream list then has a `sha256` for every stream.

Stream lists stored before this change keep their gaps (section 3.4).

## 3. `read_artifact` without `stream`

### 3.1 When it applies

- **A job ID of multi-stream output, with `offset` or `limit` and no
  `stream`:** every stream, paged by the window.
- **A job ID with no `stream`, `offset`, or `limit`:** unchanged: the
  snapshot, rendered as the call's result would be if it ended now.
- **A digest of a stream list, with no `stream`:** every stream, paged by
  the window. Without `offset` and `limit`, each stream from line 1, up to
  the default 2000 lines. A blob counts as a stream list when it parses and
  validates as a `ToolOutputManifest`, as `target_digest` already checks.
- **A `stream`:** unchanged: one stream.
- **Single-stream output:** unchanged.

The client protocol's `artifact.read` keeps its behaviour. The change is in
the `read_artifact` tool, and clients name streams themselves.

### 3.2 The window applies to each stream

Each stream is paged on its own, numbered from its own line 1, as if it were
read with its `stream`:

- `offset=-50` reads the last 50 lines of each stream.
- A positive `offset` starts each stream at that line. A stream with fewer
  lines gets a note instead of lines, such as `[stderr: 12 lines, all before
  offset 2001]`. The call is an error only when the offset is past the end
  of every stream, with the same message a single stream gives.
- `limit` is the most lines from each stream.
- The page byte limit (`MAX_PAGE_BYTES`, about 2 MiB) is split evenly among
  the streams that have lines in the window. A stream that needs less than
  its share passes the rest on to the streams after it, so a large stdout
  cannot crowd out stderr. The 4 KiB line cut is unchanged.

Numbering the streams as one document was rejected: a running job's stdout
keeps growing in front of its stderr, so line numbers would shift between
reads, and section headers would break the numbering.

### 3.3 Layout

The streams come in their declared order, each under a `[name]` header as
the call's result shows them, with one blank line between sections:

```text
[stdout]
4951: test result: ok. 212 passed
...
5000: Finished in 41.2s

[stderr]
1: warning: unused variable `x`
2:  --> src/lib.rs:12:9
```

A section that leaves lines out ends with the usual continuation note, now
naming its stream: `[120 more lines; continue with stream="stdout",
offset=2001]`. Continuing always goes through one stream. An empty stream
shows its header and `(empty)`. A running job's read still ends with
`[job … is still running: …]`, which counts each stream's lines, e.g.
`stdout 5,000 lines, stderr 2 lines so far`.

The result's display is this text, as a job snapshot's display is. Its
metadata carries one `{stream, offset, total_lines, next_offset}` entry per
stream in place of the single page's fields.

### 3.4 Streams not stored

In a stream list from before section 2, a stream with no `sha256` cannot be
read. Its section is a note: `[stderr: 3 lines, not stored; shown in full
in the call's result]`. A live job has no such gap: its capture holds every
stream.

### 3.5 Description

The tool description gains: "Without a `stream`, output with several
streams comes back with every stream, each under its `[name]` header;
`offset` and `limit` then apply to each stream on its own, so `offset=-50`
reads the last 50 lines of each."

## 4. `transfer` without `stream`

`transfer` with `{"artifact": <stream list>}` and no `stream` writes one
file that has the same layout as section 3.3, but differs in two ways:

- **No line numbers and no page limit.** Each stream is written in full, as
  stored, under its `[name]` header, with one blank line between sections.
  A stream that went past the capture limit keeps its stored head, marker
  line, and tail.
- **A stream not stored** (section 3.4) is written as the line `[stderr: 3
  lines, not stored; shown in the call's result]`.

The engine builds the combined file once and stores it as a new blob in the
session tree's store. `transfer_source` returns that blob, so the transfer
path itself is unchanged. With a `stream`, `transfer` copies that one stream,
as it does now.

The `transfer` description's `(with `stream` for one stream of retained
tool output)` becomes `(with `stream` for one stream of retained tool
output; without it, every stream, each under its `[name]` header)`.

## 5. `list_background`

A base-layer tool in the `background` group, next to `stop_background`.

- **Arguments:** none (`{}`, unknown fields refused).
- **Permission:** none. Like `stop_background`, it only reaches the
  session's own calls.
- **Published:** under the same rule as `stop_background`, only while the
  model can see a tool that can run in the background
  (`crates/engine/src/runtime/tool_execution.rs`).
- **Concurrency:** parallel.
- **Name:** a lone `<verb>_<noun>` tool that pairs with `stop_background`
  ([tool naming](tool-naming.md), rule 3).

It lists what `Engine::background_calls` returns for the calling session,
the same list the clients' background panel shows:

- the session's own calls running in the background;
- the turns its subagents are running, under each subagent's handle;
- for an ACP agent, its own running commands and subagents, marked as its
  harness's own.

It lists only calls that are running. Ended calls are left out. Their
results have already reached the model, and the
[restart notice](restart-recovery.md) names calls that a restart killed.

The result, oldest first:

```text
2 running in the background:
- job_1a2b3c4d · bash · `cargo nextest run -p engine` · running 4m12s · backgrounded by you · output so far: stdout 1,204 lines, stderr 3 lines
- explore_9f8e7d6c · delegate_subagent · `Audit the stream reads` · turn running 2m03s
Read output with `read_artifact(artifact="<job>")`; stop one with `stop_background(job="<job or subagent>")`.
```

The display argument has its newlines replaced with spaces and is cut at 120
characters, as `read_job` shows it. "backgrounded by you" or "moved to the
background by the user" follows `by`. A call with a live capture shows its
line counts; other calls leave that part out. With nothing running, the
result is `Nothing is running in the background.`

Description: "List the calls of this session running in the background, and
the turns its subagents are running: each one's job ID or subagent session
ID, tool, what it runs, and how long it has run. Read a call's output with
`read_artifact` by its job ID, and a subagent's status and latest result with
`read_subagent_result` by its session ID; stop either with `stop_background`,
by that ID." (Corrected 2026-12-14: it first sent the model to `read_artifact`
for subagents too, which takes no subagent session ID.)

## 6. Compatibility and documentation

- **Protocols:** no change. The client protocol's `BackgroundCall` and
  `artifact.read` are unchanged. The tool list clients see gains
  `list_background`, which needs no client support.
- **Stored data:** the stream list's format is unchanged. New stream lists
  have a `sha256` for every stream, which readers already accept.
- **Docs:** `docs/site/reference/tools.md` (generated tool sections, the
  background calls section, and the `read_artifact` and `transfer` sections);
  the specs index; `mkdocs.yml`.

## 7. Phases

1. **Streams:** store every stream (section 2); `read_artifact` reads every
   stream (section 3); `transfer` copies every stream (section 4).
2. **`list_background`** (section 5).

Tests cover: a digest read and a job read without `stream`, with no window,
a negative offset, a positive offset past one stream but not the other, and
past both; the byte limit's split when one stream is large; continuation
notes naming the stream; an old stream list with an unstored stream, in a
read and in a transfer; a new capture with one cut stream storing both;
`transfer`'s combined file; `list_background` with a bash job, a subagent
turn, and nothing running; and that it is published only next to a tool that
can run in the background.

## 8. Decisions

Decided by the user on 2026-12-08.

| # | Question | Decision |
| --- | --- | --- |
| D1 | What does `read_artifact` return without a `stream` for output with several streams? | Every stream, each under its `[name]` header, as the result shows them |
| D2 | How do `offset` and `limit` apply then? | To each stream on its own; a positive offset past a stream gives a note, an error only when past every stream |
| D3 | How is the page byte limit shared? | Split evenly among streams with lines to show; unused share passes on |
| D4 | A job ID with no `stream` and no window | Unchanged: the snapshot |
| D5 | What does `transfer` without a `stream` write? | One file with every stream in full under its `[name]` header: no line numbers, no page limit |
| D6 | Store every stream? | Yes: once any stream of a call is stored, every stream is |
| D7 | `list_background`'s scope | The calling session's calls and its subagents' running turns, as the client panel lists them |
| D8 | List ended calls? | No: running calls only |
| D9 | Name | `list_background`, next to `stop_background`; `stop_background` keeps its name |

## 9. Implementation notes

- Manifest detection probes blobs up to 2 MiB, the existing tree store's
  bound for recognizing manifests. Capture-generated stream manifests are
  far smaller; a hand-authored manifest padded past this bound is treated
  as an ordinary blob by unnamed reads and transfers.
- If a capture ends incomplete because the spill could not be written for a
  cut stream, but another stream was retained, the manifest stores the
  surviving preview of that stream with a marker for the unavailable output.
- The client `artifact.read` route takes a digest and a byte range, not a
  `stream` argument. It stays unchanged: clients select a stream by reading
  its digest from the manifest.
- `list_background` cuts display arguments at 120 characters as specified.
  The existing no-window job snapshot does not have this cap; it stays
  unchanged. ACP commands are labeled as harness-owned, with a reminder
  to use the harness's tools for their output and cancellation.
