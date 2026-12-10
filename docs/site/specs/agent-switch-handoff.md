# Switching agents: handing off conversation context

Status: **implemented** (2026-12-04; client protocol 1.117.0, plugin
1.54.0), with the user's decisions in [section 3](#3-decisions); see the
[implementation notes](#14-implementation-notes). The open questions of
[section 13](#13-open-questions) are implemented as proposed until the user
decides otherwise. The ACP → native follow-up is **implemented** and
replaces D4 (agreed 2026-12-09; see
[section 15](#15-acp-native-use-the-acp-compaction)).

Builds on [ACP agents](acp-agents.md) (sections 6 and 7, and its addendum
on documents as templates), [native compaction](native-compaction.md), and
[Compaction](../sessions/compaction.md).

## 1. Problem

A session can change its agent between runs: the TUI's `/agent` and the
web client's agent chip list native agents and ACP agents together. Cookie
keeps one log for the session, but the two kinds of agent read it
differently:

- **A native model reads the log.** Its context is assembled from the
  whole log since the latest checkpoint, an ACP agent's turns included: they
  are recorded as model turns of the stand-in model `acp/<agent>`, its tool
  calls under their lowercased names
  (`crates/engine/src/runtime/acp/runner.rs`, the tool-call record;
  `crates/engine/src/model_history/tests/forever.rs`, the test that starts
  with an ACP agent's run and switches to a native model).
- **An ACP agent reads only its own conversation.** "The agent keeps its
  own conversation; cookie never replays history to it"
  ([ACP agents](acp-agents.md) section 6). `lifecycle::plan`
  (`crates/engine/src/runtime/acp/lifecycle.rs`) gives an agent with no ACP
  session recorded in the log a new one (`Plan::New`), and an agent with one
  the latest it recorded (`Plan::Resume`, or `Plan::Branch` after a fork or
  revert). Its first prompt carries the agent document's body, the
  machines block, the attachment instructions, the tool instructions, the
  skills, and memory ([ACP agents guide](../extend/acp-agents.md#what-the-first-prompt-carries)),
  and nothing of the session's conversation.

So a switch to an ACP agent loses the session:

- **native → ACP:** the agent starts as a new Claude Code or Codex chat in
  the same directory, knowing nothing of what was said or done.
- **ACP A → native → A:** A resumes its old conversation and never sees
  the native turns in between. Nothing tells the user.
- **ACP A → ACP B,** including two documents over one declaration
  (`claude` → `claude-review`): B starts from nothing, or resumes its own
  stale conversation.

Only a change of machines reaches an ACP agent between its turns, as the
`<machines_changed>` block (`acp_machines_note` in `runner.rs`).

## 2. Proposal in brief

Each switch is handled on its own; a longer path is a sequence of single
switches. At the first turn of the incoming agent:

| Switch | What happens |
|---|---|
| native → ACP | Cookie compacts the session with a summary that keeps no recent messages. The incoming agent starts a new ACP session, and its first prompt carries the summary as a separate block before the input. |
| ACP → native | Use the latest usable ACP compaction summary and replay the turns after it, even if exact replay would fit. If further compaction is needed, ask the outgoing ACP agent in a fork; if the fork cannot help, stop. See section 15. |
| ACP A → ACP B | Cookie forks A's conversation and asks the fork for the summary, with the compaction agent's prompt; the answer is recorded as the checkpoint, and B starts as above. When A cannot give it, cookie summarizes natively instead. |

When a switch needs a summary and none can be made, the incoming run
stops with an error.

An agent switched back to is an incoming ACP agent like any other: it
starts a new ACP session from the summary and never resumes its old
conversation. A → native → A is ACP → native, then native → ACP; A → B → A
is ACP → ACP twice.

## 3. Decisions

Decided by the user on 2026-12-02 to 2026-12-04:

- **D1. A switch is a single step.** Longer paths are sequences of single
  switches, with no rule of their own.
- **D2. native → ACP: a native summary that keeps no recent messages,**
  made by cookie's compaction as for a manual `/compact`, with the recent
  tail budget at zero, so everything is summarized.
- **D3. The summary goes to the incoming agent as a separate block** of its
  first prompt, after the system prompt's parts (or after the appended
  system prompt, for an agent that takes one) and before the input.
- **D4 (replaced 2026-12-09).** Originally, ACP → native replayed the log
  without honoring the ACP agent's own compactions. The replacement is to
  honor those compactions as part of normal replay, not only on overflow
  (section 15).
- **D5. ACP A → ACP B: A summarizes,** answering the compaction agent's
  prompt (the body of `compaction.md`, official or authored). The
  document's `models` do not apply.
- **D6. A special rule for ACP compaction,** not a general one. Making
  `acp/<agent>` a binding `${parent_model}` can resolve to, for every
  internal agent, was considered and dropped: the approval reviewer would
  become a fork of the agent judging its own action, and the internal-agent
  input (a request built from the log) means nothing to an agent that
  already holds its conversation.
- **D7. An agent switched back to starts a new ACP session** with the
  summary (follows from D1 to D3). Its old session is kept, so a revert to
  before the switch resumes it.
- **D8. A handoff that needs a summary and gets none stops the run with an
  error.** On an ACP → ACP switch the outgoing agent that cannot summarize
  falls back to a native summary first (section 6.5). On an ACP → native
  switch there is no fallback after the fork (section 15).

## 4. When a switch hands off

A run of an ACP agent `X` **hands off** when, before its first prompt:

- the session holds a committed model turn, and
- the latest committed model turn was not made by `X`: it was a native
  model's, or another cookie agent's, an ACP agent over the same
  declaration included (agents are told apart by their cookie agent ID, as
  `AcpSessionRecord::agent` does).

The outgoing agent is the one that made that turn. The corresponding rule
for a native agent taking over from ACP is in section 15. A change of model
or effort within one ACP agent, or of model within native agents, is no
switch.

The rule reads the log, not the picker: changing the picker back and forth
costs nothing, and the work happens when the incoming agent's first run
starts, whatever starts it (a user message, a cron job, a webhook, a wake,
a delegated message). A brand-new session, whose first run is the ACP
agent's, does not hand off.

`lifecycle::plan` gains the rule ahead of its others: a run that hands off
gets `Plan::New`, whatever `X` recorded before. A revert to before the
switch removes the switch's checkpoint and the new session's record with
the rest, so `plan` sees what it saw before and resumes or branches as
today. A fork of the session after the switch forks the new ACP session
as today.

## 5. native → ACP: the native summary

The handoff compacts the session as `compact_session_direct`
(`crates/engine/src/runtime/compaction.rs`) does, with these differences:

- **No recent tail.** The checkpoint's effective `keep_recent_tokens` is
  `0`, so `boundaries.recent_from_seq` is `null` and the summary covers the
  whole active history (everything since the previous checkpoint, with that
  checkpoint's summary, which the update prompt merges).
- **The outgoing run's policy.** `compact_session_direct` takes the
  policy and model of `last_run_started()`. The handoff runs inside the
  incoming run, so it takes the latest run before it that committed a model
  turn: the outgoing native run. `${parent_model}` is that run's active
  model, which keeps its prompt cache warm.
- **No provider window.** The incoming agent cannot use an opaque window,
  so the handoff skips the native compaction call and writes the summary
  alone. A later native run on the window's model continues on the summary
  as any other model does.
- **The reason** is recorded on the checkpoint (section 8).

The compaction agent's fallback chain, timeout, context-fit retry, and
`max_summary_bytes` apply as for any compaction; when the chain gives no
summary, the run stops (section 6.5). The checkpoint is an
ordinary one: a later native run reads its summary and what follows, and
the next compaction merges it.

## 6. ACP A → ACP B: the outgoing agent's summary

A's conversation already holds everything since the latest checkpoint:
its ACP session started from that checkpoint's summary (D7), or at the
session's start, and every turn since was its own. It also holds what the
log does not: its own reasoning, the files it read, its subagents' work.
So A writes the summary.

### 6.1 The coverage check

A summarizes only when its conversation covers the span the checkpoint
replaces. That holds when:

- A's current ACP session started at or after the latest checkpoint (its
  record's `seeded_by_checkpoint`, section 8, names it), or the session had
  no committed model turn before A's session started; and
- every committed model turn since that start is A's.

The handoffs of this spec make it hold. It fails for a session from before
this spec (native turns, then A resumed without a summary), and then cookie
summarizes natively (section 6.4).

### 6.2 Asking a fork

1. Cookie forks A's conversation at the point the log keeps, as `plan`
   reads it for A: the latest record's end for `Plan::Resume`, or `from` at
   `message_id` for `Plan::Branch` (a cookie fork or revert since). The
   fork is an ACP session of its own (`session/fork`), started on A's
   process, which cookie starts and resumes first when it was shut down
   while idle.
2. When A's mode option offers a planning mode (`acp.mode` values the
   agent lists, such as Claude Code's `plan`), the fork is put in it.
3. Cookie sends one prompt: the compaction agent's instruction, rendered
   as for a native compaction (`compaction_instruction` with no focus, its
   update variant when A's session was seeded with a summary).
4. During the turn, every permission request the agent sends is denied and
   every question it asks is declined, without reaching the user. Reads the
   agent runs without asking happen and are not shown.
5. The summary is the turn's final assistant message (`end_turn`, as an
   ACP run's final text is taken). An empty message, one over
   `max_summary_bytes`, a turn that fails or that the agent ends as
   `cancelled`, `max_tokens`, or `refusal`, or a turn past the timeout
   (section 6.3) gives no summary, and cookie summarizes natively
   (section 6.4). The user cancelling the run is not one of these: it
   stops the handoff whole (section 6.5).
6. Cookie deletes the fork (`session/delete`), or closes it when the agent
   cannot delete. A's own session is left as it was.

The summary is recorded as the checkpoint of section 5, its summarizer
being `acp/<A>` (section 8). It is held to `max_summary_bytes` like a
native summary: a longer answer counts as no summary (step 5).

### 6.3 Limits

- **Timeout:** 10 minutes, fixed. A large Claude Code conversation on a
  slow model takes longer than the compaction agent's 3 minutes.
- **Cost:** the agent's usage reports are recorded on the incoming run, as
  an internal agent's are, priced when cookie can price the agent's model.
- **No fork:** an agent whose process does not offer `session/fork`, or
  whose fork cannot start at the given message when `plan` branches, is not
  asked.

### 6.4 When A cannot summarize

Cookie summarizes natively, as in section 5, when:

- the coverage check fails;
- A cannot be reached: its runtime is away, it is turned off, or its
  declaration is gone;
- A cannot fork (section 6.3);
- the fork gives no summary (section 6.2, step 5).

The native summary needs a model, and the outgoing run's is `acp/<A>`.
`${parent_model}` then resolves to the model of the latest native run in
the session, and is skipped when there is none; the built-in compaction
prompt, whose chain is `${parent_model}` alone, adds `${utility_model}`
after it for handoffs. The transcript notes why A did not summarize.

This summary reads the log, so it sees A's turns as cookie recorded them
(its messages and tool calls, not its reasoning or its subagents' work),
and starts with no warm prompt cache, since the latest run was A's.

### 6.5 When nothing summarizes

When no summary can be made, the incoming run fails with an error before
the agent's ACP session starts (D8). That is when, on native → ACP, the
compaction agent's whole chain fails, and on ACP → ACP, A gives no summary
and the native fallback fails too or has no model. The error names the
incoming agent, why each summarizer failed, and the ways out:

```text
can't hand the session to `codex`: `claude` gave no summary (its runtime
`lab` is away) and no native model is available to summarize (the session
used none, and `utility_model` is not set). Attach `lab`, set
`utility_model`, or switch back to `claude`.
```

Nothing is recorded but the failed run: no checkpoint, and no ACP session
for the incoming agent. Its input stays in the session as with any failed
run, and the agent's next run tries the handoff again over the same span. A
run started by a cron job, a webhook, or a wake fails the same way, and
reports the failure as such runs do. Cancelling the run while the handoff
runs cancels both and commits nothing.

## 7. The incoming agent's first prompt

The new ACP session's first prompt carries, as content blocks of one
`session/prompt`:

1. the parts it carries today (for an agent without a system prompt), or
   nothing extra (for one that takes it as `sessionCapabilities.systemPrompt`);
2. the summary, as its own text block:

   ```text
   <session_summary>
   This session ran earlier with other agents. What follows is a summary of
   it up to now, written for you to continue from.

   <the checkpoint's summary>
   </session_summary>
   ```

3. the announcements a first prompt carries today (deferred tools on
   demand), then the input.

The block is not put in the appended system prompt: cookie sends that
again on every resume and fork, where the summary would go stale, while in
the conversation the agent's own compaction handles it as any other
content. It is sent once, in that session's first prompt. When cookie later
has to start yet another ACP session because the agent lost the one it had,
that session's first prompt carries the latest checkpoint's summary again,
as it carries the other parts again today.

The title rule that ignores an agent's title repeating what cookie put
ahead of the user's first message
([ACP agents guide](../extend/acp-agents.md#what-the-first-prompt-carries))
covers the summary block too, so Codex, which names a session after its
first message, does not take its title from the summary.

## 8. Protocol and storage

- **`CheckpointReason::AgentSwitch`** (`"type": "agent_switch"`), on
  `context_checkpoint_committed.commit.reason`: `{"from": <agent ID>,
  "to": <agent ID>, "summarized_by": "native" | "agent"}`, with
  `"fallback"` naming why A did not summarize when `summarized_by` is
  `native` on an ACP → ACP switch (`no_coverage`, `unreachable`,
  `no_fork`, `no_answer`). `CheckpointReason` is an open enum, so readers
  that do not know it treat it as no reason.
- **The summarizer** of an agent-written checkpoint is recorded as the
  agent's `acp/<agent>` model reference, where a checkpoint names the model
  that summarized.
- **`AcpSessionRecord::seeded_by_checkpoint`**, optional: the sequence of
  the checkpoint whose summary the session's first prompt carried. Absent
  in records written before, which the coverage check treats as unseeded.
- The fork of section 6.2 is not recorded as an ACP session of the cookie
  session: it is deleted before the handoff ends, so neither revert nor
  delete need to know it. An `acp_session_started` is never written for
  it.

A client protocol minor bump, for clients that show the reason. No history
format change: both fields are optional.

## 9. Clients

- While the handoff runs, the session shows `compacting`, as for any
  compaction; steering and queueing behave as during a manual one.
- The checkpoint's row says who summarized for whom: `Summary for codex
  · by claude` (agent-written) or `Summary for codex · by Opus` (native).
  A fallback says why in the row's details.
- The incoming agent's pinned system prompt rows gain a `session summary ·
  codex` row showing the block, like the memory row.
- No change to the agent pickers.

## 10. Phases

1. **native → ACP.** Section 4's rule in `plan`, the native summary of
   section 5, the first prompt of section 7, `AgentSwitch` with
   `summarized_by: native`, `seeded_by_checkpoint`, and the clients' rows.
   ACP → ACP switches use the native summary in this phase.
2. **ACP → ACP.** The coverage check and the fork of section 6, the
   fallbacks, and `summarized_by: agent`.
3. **Documents** (section 12).

Each phase is committed and pushed on its own.

## 11. Verification

The test rules of this repository apply: existing tests the change breaks
are fixed, and new ones are written only when the user asks. Each phase is
checked by hand on a scratch daemon with a native model and the `claude`
and `codex` agents: native → claude, claude → native → claude, claude →
codex, claude → claude-review, a revert to before a switch, and a switch
with claude's runtime away.

## 12. Documents to update on landing

- [ACP agents guide](../extend/acp-agents.md): "What the first prompt
  carries" (the summary block), "Forking, reverting, and deleting a
  session", and a new "Switching agents" section.
- [Compaction](../sessions/compaction.md): the handoff checkpoint.
- [Events](../reference/events.md): `agent_switch`,
  `seeded_by_checkpoint`.
- [ACP agents spec](acp-agents.md) section 6: the sentence "cookie never
  replays history to it", pointing here.
- [Protocol changelog](../reference/protocol-changelog.md).

## 13. Open questions

- **The timeout (section 6.3):** fixed at 10 minutes, or the compaction
  agent document's own timeout when it sets one?
- **The planning mode (section 6.2, step 2):** worth setting, given every
  permission request is denied anyway?

## 14. Implementation notes

Phases 1 and 2 landed together (2026-12-04): the existing tests of a switch
between two ACP agents needed the outgoing agent's summary, which phase 2
brings, and would otherwise have been rewritten twice.

- **Detection reads no log.** A run of an ACP agent asks the log's index
  for the latest turn's model (a new index field, so `STATE_VERSION` 13),
  the agent's latest record's `seeded_by_checkpoint`, and the latest
  checkpoint's sequence; only a checkpoint after the latest turn reads the
  model context. A normal ACP turn reads nothing more than before.
- **A session started without a summary settles nothing.** Setting an
  agent's option resumes its earlier session, which records a start; only a
  record with `seeded_by_checkpoint` counts as holding the session. A resumed
  or forked session carries its source's `seeded_by_checkpoint`.
- **`utility_model` follows the compaction agent's models in every
  handoff,** not only behind the built-in compaction prompt (section 6.4).
- **A handoff checkpoint records its size as at least one token less than
  before.** A checkpoint must shrink the context, and a summary can outgrow a
  short session; without this, a switch after one short exchange failed.
- **The transcript says the agent starts from the summary** with a notice
  after the checkpoint row, rather than with a pinned `session summary` row
  (section 9).
- **The fork's usage is not recorded** (section 6.3). Its planning mode is
  set when a `mode` option offers the value `plan`.
- **Its earlier session is closed** when the incoming agent had one live in
  the session; another agent's live session is left as before.

## 15. ACP → native: use the ACP compaction

The outgoing agent compacts its own conversation and Cookie records its
`acp_session_updated.compaction` updates. The old rule replayed the turns
that the ACP agent had already compacted. That is wrong even for a native
model with room for those turns. It also lets an ACP conversation that fits
its own model overflow a smaller native model and its summarizer.

When a native run takes over from an ACP agent, build its conversation from
the active branch of the log as follows. Do not send reasoning recorded
from ACP as native model history, even when both agents use the same
underlying model: ACP's recorded reasoning has no native provider replay
state. Keep the reasoning in the transcript, and replay assistant text
and tool exchanges normally. Native turns keep their usual replay rules.

1. **Use the latest usable ACP compaction summary.** Look for a completed
   update with nonempty summary text in the outgoing conversation, not a
   compaction on another conversation or one already covered by a later
   Cookie checkpoint. Use that one summary, not a stack of ACP summaries.
   Treat it as covering the preceding history of that ACP conversation;
   the adapter need not prove which message it actually summarized. Use
   the update's position as the replay boundary and keep a whole turn if
   the boundary would split it. Do not replace earlier context the ACP
   conversation was never given. Replay the later turns, ACP or native, and
   include the new input verbatim and exactly once. The summary is
   conversation context, not a system instruction.

   **The existing ACP update is the marker.** As agreed 2026-12-09, do not
   write another event, turn the update into a Cookie checkpoint, or copy
   its summary. Read the marker whenever building native model history,
   including the history used for later compaction, so old turns cannot
   come back on the next reply. A newer Cookie checkpoint that covers this
   part of the conversation takes over. Reverting past the ACP update
   removes the marker along with the update. The full transcript is
   unchanged.
2. **If there was no completed compaction to honor,** use ordinary native
   replay from Cookie's active checkpoint, or from the start without one.
   Failed and cancelled ACP compactions do not cut history. Check the fit
   of the resulting native request, including the system prompt, tools,
   and new input, against the incoming model's effective input budget.
   Fit decides whether to compact further, never whether to honor the
   ACP summary. If the request fits, send it without a handoff model call.
3. **If the result will not fit, or a relevant completed ACP compaction
   provided no usable summary,** ask the outgoing agent for a fresh summary
   in a fork (sections 6.1–6.3). Do not send the incoming input to the fork.
   On success record an `agent_switch` summary checkpoint with
   `summarized_by: agent` and send the resulting native request once.
   Do not add a separate fit check for the fork's answer before saving it;
   the native model can reject the request if it is still too long. A
   first-request context-length refusal before any output can take the
   fork path once if the initial fit check missed and the fork has not
   already been tried.
4. **If the fork cannot help, stop.** An unavailable or unsupported fork,
   incomplete coverage, an invalid or missing answer, or a summary that
   still does not fit fails the incoming run with a clear reason. No
   native summarizer fallback, no chunking and no revival of the replaced
   history. If a valid fork summary was saved and the native model then
   rejects it for length, stop with that error; do not ask the fork again
   or run the normal overflow compactor. The user can switch back or choose
   a larger native model when the problem is fit.

This is a best-effort boundary, not a guarantee that the ACP summary
contains every detail before it. It changes what the native model reads,
not what the user can still see or revert to. It does not change any of the
ACP-incoming fallbacks in section 6.

Check a small transcript with multiple ACP compactions (the latest summary
wins even though the whole transcript fits, and no new checkpoint is
written), a compaction in a tool turn (the turn is kept whole), later
native turns, native compaction, and restart (old turns do not return),
and a revert that removes the compaction (the cut goes with it). Also
check no recorded compaction, completion without a summary, overflow with
a usable fork, a fork that fails, and a saved fork summary that the native
model refuses for length. A failed fork writes no checkpoint; a length
refusal after the fork starts no further summary attempt. In each
successful switch the new input appears exactly once.
