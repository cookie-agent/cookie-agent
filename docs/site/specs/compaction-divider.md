# The compaction divider

Status: **implemented** (2026-12-15; no protocol change). The user approved
design A, the divider, on 2026-12-15. The approved mockups are kept as
previews:
[design, light](compaction-divider/design-light.html) and
[dark](compaction-divider/design-dark.html) (option A, the top half), and
the seven states while compacting, in
[light](compaction-divider/progress-light.html) and
[dark](compaction-divider/progress-dark.html). Builds on
[native compaction](native-compaction.md) and
[cache-aware idle sessions](cache-aware-idle.md).

## 1. Problem

The transcript showed a compaction as a one-line row, "context compacted",
with a summary that opened to the text the model reads. It did not say
what the session's model continues from. With native compaction, a
checkpoint can carry both a provider window and a summary. The window
serves only the model that made it, so after a model switch the model
reads the summary even though a window exists. While compaction ran, the
row showed only how long it had run and how many messages waited. It did
not show which jobs ran, and a failed compaction left only a diagnostic.

## 2. Design

A compaction is a break in the conversation: a thin rule across the
transcript with a pill in the middle and the row's action at the right.
Long pill text is cut off with an ellipsis, so the action stays on the row.

**Finished.** The pill reads "Context compacted" with the token change
("182k → 14k tokens"), and **Revert** sits at the right. A line under it
says what the session's current model continues from, and a link opens
the summary as a card. The card shows the summary as rendered markdown:
the raw summary, not the frame the model reads it in.

| Checkpoint | Line under the pill | Link |
| --- | --- | --- |
| Window the current model can use | chip "*model* continues from *Provider*'s native window" | **Backup summary**; the card notes that it is used after a switch to another model or agent, and that *model* doesn't read it |
| Window for another model | amber chip "*model* continues from the summary", muted "*Provider*'s window is only for *window model*" | **Summary** |
| No window | none | **Summary** |
| A native call the client saw ended without a window | chip "*model* continues from the summary", muted "*Provider*'s native compaction failed" | **Summary** |
| ChatGPT in-stream window | pill "Compacted by the server", chip "*model* continues from the server's compaction" | **Backup summary** |

The handoff, before-cache-expiry, and agent compactions keep their own
pill text ("Session summarized for …", "Compacted before the cache
expired", "Compacted by the agent").

**In progress.** The pill has a spinner and an accent outline:
"Compacting context · 182k tokens · 12s · 1 message waits", with the same
timer and waiting count as the row it replaces. The rules shimmer (not
with reduced motion), and **Cancel** at the right cancels the compaction
as Stop does. Under the pill, one chip per job: "*Provider* native window"
and "Backup summary" when native compaction runs beside the summary, or
"Writing summary" for a summary alone. A job's chip turns ✓ when it
finishes. Waiting messages stay in the queue box; the pill only counts
them.

**Failed.** A compaction whose summary failed leaves a red pill,
"Compaction failed", in its place, with one line saying why and that the
session continues at its size, and **Retry** at the right. Retry shows
only on the newest compaction row while the session is idle, and compacts
again without a focus.

The TUI draws the same states in its one-line style: `⊟ Context compacted
182k → 14k tokens ─── [revert]`, the chips as text under it, and
`▸ backup summary` / `▸ summary` to open the card. **Cancel** and
**Retry** are `[cancel]` and `[retry]`, and both are hoverable.

## 3. Data rules

- The window's provider and model come from `NativeContextWindow::scope()`.
- The current model can use the window when the session's current
  selection has the same provider ID and model ID. A variant change keeps
  the window. With no current selection known, the window counts as
  usable.
- An in-stream window is recognised by its payload format
  (`oven.openai.responses.in_stream_compaction.v1`).
- The native job runs from `NativeCompactionStarted` until
  `NativeCompactionFinished`; the summary job finishes when the checkpoint
  commits, or when the compaction agent's run lands inside a run.
- A failure is the compaction agent's `InternalAgentFinished` with a
  failed outcome while its row is in the transcript.
- The shared logic is in `crates/client_state` (`rows.rs`: the jobs, the
  divider's label, continuation, and link); the web client and the TUI
  only draw it.

## 4. Not done

These need information no event carries today, so they were left out to
avoid a protocol change:

- **The ChatGPT in-stream state before its checkpoint lands.** The
  client cannot tell an in-stream compaction from a summary-only one until
  the checkpoint commits, so it shows "Writing summary" while it runs, not
  the server's compaction with a running backup summary.
- **Why a native call failed.** No event carries the reason, so the line
  says only that *Provider*'s native compaction failed. The client knows a
  native call failed only if it saw the call live; a session opened later
  shows the plain summary case.
- **The window's token count** on the finished native chip.

A legacy checkpoint that holds only a native window no longer lists the
window's adaptor and resource details.
