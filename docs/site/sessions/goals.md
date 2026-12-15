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

Pausing or cancelling a goal stops its reminders. If the agent is still
working, or something else will wake it (a subagent, a plugin, a queued
message), it is told at its next model request that the goal was paused or
cancelled, to stop pursuing it, and to follow your directions; that wake
does not resume the goal. Pausing does not cancel a request in flight,
stop subagents, or undo what was done: use Stop (`/cancel`) for that.

## Background work and plugins

Automatic continuation waits until background work has reported and every
[plugin](../extend/plugins.md) the session hears from is ready, so work a
plugin recovers after a restart can arrive before the agent goes on. A
plugin that fails or is disabled is shown as a notification and holds the
goal's continuation; it never counts as work done. What waits for the
session is listed above the composer (see the
[TUI](../clients/tui.md#steering-queueing-and-the-pending-strip) and the
[web client](../clients/web.md#sessions-and-chat)).

## See also

- [Sessions](index.md) — session persistence, revert, and fork
- [Compaction](compaction.md) — how history checkpoints interact with durable
  goal state
- [Goal requirements](../specs/goal-requirements.md) — tool contracts, prompts and completion rules
- [Goal mode and producers](../specs/goal-mode.md) — producer delivery and recovery
- [Plugins](../extend/plugins.md) — how plugins send into sessions
