# Goal Mode

A goal keeps a root session working toward an outcome across runs. Give it the
outcome and the evidence that would convince you. For example:

> Reach at least 90% accuracy on the validation set, averaged over five runs.
> Record the scores and the configuration that produced them.

If the average is 88%, running all five evaluations is not enough. The agent
keeps working until it verifies the objective, needs your help, or you pause
or cancel the goal.

## Activation and goal bar

Choose `/goal` in the [command palette](../clients/tui.md#command-palette) and
enter the objective. You can also ask a native agent to start a goal in your
own words. A root session can have one unfinished goal. To change its objective,
cancel it and start another.

The bar above the composer shows progress and elapsed time since the goal
started. Open it for the full objective, requirements and any evidence or
blocker. In the TUI, F6 focuses the bar, Left/Right or Tab moves between
controls, Enter selects one and Esc returns to the composer. On the web, use
the Goal tab in the session panel, or the bottom sheet on a phone.

| State | What happens next |
| --- | --- |
| Active | The agent works toward the objective. You can **Pause** or **Cancel**. |
| Waiting | An active goal is waiting on background work. The result can wake the session; you don't need to resume it. |
| Paused | Automatic goal work stops until you **Resume**. You can also **Cancel**. |
| Blocked | The agent explains what it needs. Provide the missing input or access, then **Resume**, or **Cancel**. Sending a message alone does not resume it. |
| Completed or cancelled | The bar disappears. The last goal remains in details, including completion evidence when supplied. |

Waiting is a view of session activity, not a separate goal status. A blocker
requests your attention once through the notification system. It does not put
the session on hold: ordinary messages and background results can still arrive.

## Checklist and tools

You and the agent see the same checklist. Each row describes a condition for
success. It can be pending `[ ]`, in progress `[~]` or completed `[x]`. Several
can be in progress. Only completed requirements count toward the total.
The agent can add, edit, reorder, remove or reopen requirements, but cannot
change the original objective.

- `goal_create` starts a goal with an objective and optional requirements.
- `goal_read` returns the current goal, including its status and requirements.
- `goal_update` can replace the whole ordered list, report completion or a
  blocker, or do both in one update. An omitted list keeps the existing one.
  A supplied list must be nonempty. If the update fails, nothing changes.

**Checking the last box does not end the goal.** The agent must verify the
whole objective and explicitly report `completed` with a reason citing the
evidence. The engine requires a nonempty list with every requirement completed
and a nonblank reason. The working agent judges the evidence, not a separate
reviewer. If no further progress is possible without outside intervention, it
can report `blocked` with a reason even before establishing requirements.

Only active goals accept agent updates. A run still working on an older goal
cannot update a replacement until it reads the new goal. Only you can pause,
resume or cancel. Resuming keeps the requirements and gives the agent the
previous blocker as context.

The [goal tools](../reference/tools.md#deferred-tools) are root-only. Delegated
sessions do not inherit them. An [ACP agent](../extend/acp-agents.md) has them
only if an active, paused or blocked goal existed when the run started. The
tools need no permission; setting a goal doesn't grant any other permissions.

## Continuations

When the agent calls `goal_create`, it receives the starting instructions and
goal in the tool result, not a second user message. When you use `/goal`, the
engine starts work with a **Goal started** reminder instead. If that reminder
is discarded before it reaches the model, the next one still introduces the
goal. Once introduced, a goal gets **Continue the active goal** reminders,
even after compaction, restart or pause and resume.

Reminders carry the objective and full requirements, even if all are checked.
They wait until the session is idle, no real input or reminder is pending and
other producers (such as background subagents) have finished. The engine
rechecks these conditions at run start so real messages take priority.

## Pause, cancel, and interruption

Pausing or cancelling a goal stops future goal continuations. The engine also
durably queues a steering notification before closing the producer registration
if the root has an active run, other live producers (excluding the goal's own
registration), or queued real messages. This includes an idle root waiting for
subagent results or plugin work. At the next safe model API request, the model
is told that the goal was paused or cancelled, to stop autonomous pursuit of
that old goal, and to follow your directions.
These are durable lifecycle-control messages, separate from continuation
reminders, so closing the goal controller does not remove them.

Because the notification uses steer delivery, it can wake a normal root run
when the root is idle but has other producers or queued real messages. That
wake does not resume goal reminders: the goal remains paused or cancelled.
A fully idle root with no other live producers and no queued real messages
saves the lifecycle change without starting an announcement run. The goal's
own registration or pending reminder alone does not trigger one.

This does not cancel an in-flight request, abort active delegations, or undo
actions already emitted. The existing explicit interrupt
(`/cancel`) remains unchanged and separate from goal lifecycle controls.

## Producers: plugins and background work

Background delegation results and plugin-originated messages reach the session
through runtime **producer registrations**. Registrations are runtime-only:
they vanish on restart. Messages that were accepted before a restart are
durable, and accepted-but-unconsumed messages that have not been discarded are delivered after recovery
even if their producer never re-registers.

Each message is sent in one of two modes, chosen per send:

- **Steer** — inserted into the next model API request, including mid-run at a
  tool boundary. It never cancels an in-flight request. Background subagent
  results always steer; a steer to an idle session starts a normal run.
- **Queue** — starts a subsequent normal run. While a run is active it is
  persisted and deferred, then delivered when the session is idle.

Pending and admitted producer messages in either mode appear in the existing
queue strip above the goal bar and composer, which automatically shows and hides with its
contents. Messages reserved for a model request are hidden while claimed; release
after a failed/cancelled attempt returns them to the strip unless already consumed
or discarded. Discarded messages are removed from the strip. Producer messages
cannot be recalled into the user composer; displaying them does not make them
user-authored input.

The producer's owner can discard its own waiting message through the producer
discard API, even after unregistering, because accepted messages are independent
of runtime registrations. Discard is durable and retrying an owned already-discarded
message is idempotent; another owner cannot discard it. Only unclaimed waiting
messages qualify, including admitted messages not yet reserved by the engine.
Reservation happens before provider dispatch, so a claimed message cannot be
discarded even if the provider has not received it yet. Releasing all claims
makes an unconsumed, undiscarded message waiting again. In-flight or consumed input
cannot be retracted, and discard cannot undo actions already taken.

After a restart, producer-capable plugins reconstruct their own pending work
from their own storage or the external services they front; the engine does
not replay plugin state for them. A goal's automatic continuation waits until
all tracked producer-capable plugins report ready, so recovered external work
can register before the agent resumes. A failed or disabled producer is
surfaced as a notification and holds goal continuation; it is not silently
treated as work done. Already accepted real messages can still be delivered.

There are no watchdogs or deadlines for producers. A producer that registers
and then stalls stays visible in the runtime inspection API (a read-only
snapshot of registrations) and blocks automatic goal continuations, but no TUI
command manufactures a wake around it. A plugin that never finishes startup
recovery can likewise keep the readiness barrier waiting indefinitely.
The engine also makes no exactly-once
claim: a producer that does not see an acknowledgment retries with the same
sender-chosen idempotency key, and the engine deduplicates the retry, but external side effects
of a repeated attempt are the producer's own concern.

## See also

- [Sessions](index.md) — session persistence, revert, and fork
- [Compaction](compaction.md) — how history checkpoints interact with durable
  goal state
- [Goal requirements](../specs/goal-requirements.md) — tool contracts, prompts and completion rules
- [Goal mode and producers](../specs/goal-mode.md) — producer delivery and recovery
