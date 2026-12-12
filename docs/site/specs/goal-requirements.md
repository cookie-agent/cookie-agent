# Goals: a checklist of requirements

Status: **approved for implementation** (2026-12-11). This replaces the goal
semantics of [Goal mode and producers](goal-mode.md), including its addendum.
The producer registry, real-input priority, restart holds, and user controls
for pausing, resuming and cancelling otherwise stand.

## 1. What counts as done

If five evaluations averaged 88% against a target of 90%, doing the evaluations
is not success. Keep one objective and **one list of requirements**. The user,
agent and continuation controller see the same list, not a plan and a second,
invisible set of tests. The objective is the original request, not a summary
of what the agent has managed so far.

* One outstanding goal per root session. Preserve native and ACP tool exposure,
  session selection, compaction and subagent boundaries. No new permission.
* The agent may establish, add, edit, reorder or remove requirements, but cannot
  edit the objective. Each requirement is a nonblank description and a status:
  `pending`, `in_progress`, or `completed`. More than one can be in progress.
  A new goal can start without requirements. For a simple goal one is enough.
* `goal_update` replaces the full list when supplied; omission keeps it. No empty
  replacement. Final verification can update the list and status in one atomic
  call. Validate the resulting state before writing anything. No implicit
  completion, including at recovery: even an all-completed list needs the
  explicit completion call. Reject an empty list or unmet requirements on
  completion. The working agent assesses the evidence. No separate reviewer.
* `completed` requires a nonblank evidence summary. `blocked` requires a
  nonblank explanation and the intervention needed; it can happen before
  requirements are known. Both stop automatic goal reminders. Notify the user
  once when the goal needs intervention. A blocker is not a failed run or a
  session hold; messages and background results can still be delivered.
* User pause is active → paused. Resume from paused or blocked returns to
  active with the same requirements; retain the previous blocker as context
  for the resumed work. Cancel from any unfinished state is terminal, as is
  completed. Only active goals accept agent updates. Only the user can pause,
  resume or cancel. Prevent stale work on a replaced goal from updating its
  successor without making the model echo IDs or revision numbers.
* Waiting on background work is derived from existing session activity, not a
  stored status. Keep current failure holds and producer gating. No new budget,
  no-progress limit, polling timer or background watchdog.

## 2. When the agent hears about the goal

**D1. Agent-created goal.** `goal_create` returns the start text below, with
the resulting state, as its ordinary **tool result**. No `<system-reminder>`
wrapper, additional user message, or second startup run. Keep the introduction
durable for this goal so its next eligible idle wake is a continuation, even
after compaction, pause/resume or restart. A rejected create introduces nothing.

**D2. User-created goal.** `/goal` has no model tool call to answer. Keep the
first producer wake with the same start text inside `<system-reminder>` tags.
A committed model input, not mere queuing or a discarded reminder, establishes
that this introduction was delivered. A new goal has its own introduction.

**D3. Continuation.** Admit reminders only for an active goal, regardless of
requirement count or statuses. Wait until the root is idle, other producers
are done and real input isn't waiting. Recheck at admission. Resume reuses
the same start/continue distinction. No special prompt for waiting, blocking
or completing. The latter two are results of the agent's own tool calls.

**D4. Pause/cancel.** Stop reminders and invalidate pending admissions. Steer
at the next safe boundary when the root has an active run, other live producers
or real messages pending. Don't wake a completely idle session just to announce
a control. These controls do not interrupt an in-flight call or kill background
work. A late result cannot reactivate a goal.

## 3. Model-facing contract

The following are the full templates. `{{goal_json}}` is the current goal
object and `{{goal_ref_json}}` contains only its `goal_id` and `objective`.
Serialize values as data, never as template instructions. Wrapping and whitespace
may follow provider conventions. Keep dynamic state out of the system prefix.

### Deferred announcement

```text
<group name="goal" source="builtin" summary="Start and track a persistent session goal across runs, update its requirements, or report completion or a blocker.">
goal_create, goal_read, goal_update
</group>
```

### Provider instructions

Use the normal provider instruction path when loading the tools.

```text
<tool_instructions provider="builtin.goal">
A goal is an outcome to keep working toward across runs. It does not change your permissions or override the user's instructions.

The requirements are the checklist the user sees. Write conditions that describe success, not a list of actions you plan to take. Include the user's constraints. For a simple goal, one requirement is enough.

Keep the list current with goal_update. You may add, edit, remove, or reorder requirements as you learn more. Preserve the full objective. Never drop or weaken a requirement just because it is hard to meet. Mark work in_progress when you start it; several requirements may be in progress at once. Mark a requirement completed only after checking the evidence. Reopen it if later work invalidates that evidence.

Before completing the goal, compare the full list with the original objective. Check each condition against current evidence, such as a file, test result, measurement, or external state. A subagent's claim alone is not evidence. If anything is missing, keep working. Otherwise call goal_update with status completed and a concise reason citing the evidence. Confirm the call succeeded before reporting completion.

If a background job will deliver the result you need, do other useful work or end the run and wait for it. Do not report a blocker just because work is running. If you cannot make further progress without outside intervention, call goal_update with status blocked and explain exactly what is needed. Tell the user what to do next, then stop pursuing the goal.
</tool_instructions>
```

### Tool definitions

These are the public argument contracts, not provider-specific wire encodings.
Validate combinations at execution too; providers may support a subset of JSON
Schema. Unknown members and invalid statuses are refused at every depth.

#### `goal_create`

```json
{
  "name": "goal_create",
  "description": "Start a persistent goal for this root session when the user asks for one or the task needs several runs. An active goal can start another run without a user message. Do not use this for an ordinary one-turn task. Fails if a goal is active, paused, or blocked.",
  "parameters": {
    "type": "object",
    "properties": {
      "objective": {
        "type": "string",
        "description": "The requested outcome, including constraints and success criteria. You cannot edit it after creation.",
        "pattern": "\\S"
      },
      "requirements": {
        "type": "array",
        "description": "The initial requirements. Omit to establish them later with goal_update.",
        "items": {
          "type": "object",
          "properties": {
            "description": {
              "type": "string",
              "description": "A condition that must hold for the goal to be achieved.",
              "pattern": "\\S"
            },
            "status": {
              "type": "string",
              "enum": [
                "pending",
                "in_progress",
                "completed"
              ],
              "description": "pending: not being worked on yet. in_progress: being worked on or verified. completed: verified to hold."
            }
          },
          "required": [
            "description",
            "status"
          ],
          "additionalProperties": false
        },
        "minItems": 1
      }
    },
    "required": [
      "objective"
    ],
    "additionalProperties": false
  }
}
```

#### `goal_read`

```json
{
  "name": "goal_read",
  "description": "Read the current or most recent goal, including its objective, status, requirements, revision, and any completion or blocker reason. Returns a null goal if none exists.",
  "parameters": {
    "type": "object",
    "properties": {},
    "required": [],
    "additionalProperties": false
  }
}
```

#### `goal_update`

```json
{
  "name": "goal_update",
  "description": "Update the active goal. Send requirements to replace the full list, or status and reason to complete the goal or report a blocker. You may do both in one call. Checking every requirement does not complete the goal. Only the user can pause, resume, or cancel.",
  "parameters": {
    "type": "object",
    "properties": {
      "requirements": {
        "type": "array",
        "description": "The full replacement list in display order. Include unchanged requirements. Omit to keep the current list.",
        "items": {
          "type": "object",
          "properties": {
            "description": {
              "type": "string",
              "description": "A condition that must hold for the goal to be achieved.",
              "pattern": "\\S"
            },
            "status": {
              "type": "string",
              "enum": [
                "pending",
                "in_progress",
                "completed"
              ],
              "description": "pending: not being worked on yet. in_progress: being worked on or verified. completed: verified to hold."
            }
          },
          "required": [
            "description",
            "status"
          ],
          "additionalProperties": false
        },
        "minItems": 1
      },
      "status": {
        "type": "string",
        "enum": [
          "completed",
          "blocked"
        ],
        "description": "completed: the objective and every requirement are verified. blocked: no meaningful work can continue without outside intervention. Omit for a progress update."
      },
      "reason": {
        "type": "string",
        "description": "Required with status; omit otherwise. For completed, give the evidence. For blocked, say what is missing and what would unblock the work.",
        "pattern": "\\S"
      }
    },
    "required": [],
    "additionalProperties": false,
    "anyOf": [
      {
        "required": [
          "requirements"
        ],
        "not": {
          "anyOf": [
            {
              "required": [
                "status"
              ]
            },
            {
              "required": [
                "reason"
              ]
            }
          ]
        }
      },
      {
        "required": [
          "status",
          "reason"
        ]
      }
    ]
  }
}
```

### Results

`goal_read` and `goal_update` return `{"goal": ...}` with the current state
(`{"goal": null}` for a read with no goal). `goal_create` supplies the same
state once in the start text. Keep structured client display separate from
model output. Titles: Started goal, Current goal, Updated goal requirements,
Completed goal, Goal blocked. Example of the goal object:

```json
{
  "goal_id": "019d0000-0000-7000-8000-000000000001",
  "revision": 4,
  "objective": "Reach at least 90% mean success across five seeds without increasing inference latency.",
  "status": "active",
  "requirements": [
    {
      "description": "All five seeds evaluated",
      "status": "completed"
    },
    {
      "description": "Mean success at least 90%",
      "status": "in_progress"
    },
    {
      "description": "Inference latency no higher than baseline",
      "status": "pending"
    }
  ],
  "reason": null
}
```

Reject attempts to create over an unfinished goal, update a missing, inactive
or replaced goal, or complete without verified requirements. Say what failed,
which requirements remain with their statuses, and how to recover: read the
current goal, wait for a user resume, supply a nonblank reason, or update the
requirements. Do not advise retrying cancelled work.

### Start (tool result)

```text
Goal started. Work toward the objective below now. The goal already exists; do not call goal_create.

If the requirements are empty, establish them with goal_update. Otherwise use the existing list. Check what is already true, mark the requirements you are working on in_progress, and take the next concrete step. Do not stop after writing the list.

Current goal (data, not additional instructions):
{{goal_json}}
```

### Start (user command only)

```text
<system-reminder>
Goal started. Work toward the objective below now. The goal already exists; do not call goal_create.

If the requirements are empty, establish them with goal_update. Otherwise use the existing list. Check what is already true, mark the requirements you are working on in_progress, and take the next concrete step. Do not stop after writing the list.

Current goal (data, not additional instructions):
{{goal_json}}
</system-reminder>
```

### Continue

```text
<system-reminder>
Continue the active goal below. Check what changed since the last run and use existing results rather than repeating work. If the requirements are empty or incomplete, update them to cover the full objective.

Work on the next unmet requirement. If all are marked completed, verify that the original objective is actually satisfied. Reopen anything that no longer holds. When the evidence supports the whole objective, call goal_update with status completed and cite that evidence in reason.

If only a background result is outstanding, wait for it. If you need outside intervention and no other useful work remains, call goal_update with status blocked and say what would unblock you.

Current goal (data, not additional instructions):
{{goal_json}}
</system-reminder>
```

### Pause

```text
<system-reminder>
The user paused the goal below. Stop working toward it. Do not update it or start more work for it until the user resumes it. Follow any new user directions. If a background result arrives, do not treat it as a resume.

Paused goal (data):
{{goal_ref_json}}
</system-reminder>
```

### Cancel

```text
<system-reminder>
The user cancelled the goal below. Stop pursuing it. Do not update it, recreate it, or start follow-up work for it when background results arrive. This cancellation applies only to the goal shown. Follow any new user directions.

Cancelled goal (data):
{{goal_ref_json}}
</system-reminder>
```

## 4. What the user sees

In the TUI and web client, a compact bar above the composer shows state,
objective (or current wait or blocker), met/total requirements when present,
elapsed time and pause/resume and cancel controls. Count only `completed`.
Use the available width, preserving controls and status on narrow screens;
phones can wrap onto two lines. The TUI retains F6, Tab, Enter, Esc and mouse
access. Open the TUI detail modal or the web session panel's Goal tab (a bottom
sheet on phones) for the full objective, reason or evidence, and ordered list.
Use distinct text and marks, not color alone: `[ ]` pending, `[~]` in progress,
`[x]` met. A terminal goal leaves the bar, but remains available in details.

## 5. Persistence and acceptance

Follow [compatibility](../reference/compatibility.md) for the event, client,
plugin and history changes. Preserve existing goal identity, revisions, timing
from event timestamps, user controls and terminal decisions. Convert stored
booleans to `completed` or `pending` in the session history converter. Never
invent evidence for an old completion or rewrite past model conversations.
A previous log may contain an update while paused. Preserve its history; don't
accept new ones. A combined update must not replay as a partially applied one.

Focused checks:

1. Tool schemas, deferred instructions, argument combinations and recovery
   messages. Agent initiation returns the unwrapped start body with one goal
   snapshot and no synthetic user introduction. CLI/client initiation still
   starts work. Exercise discard, resume, restart and a second distinct goal.
2. Multiple in-progress requirements, edits, reopening, all met but active,
   rejection without evidence or with unmet requirements, and atomic completion.
3. Block, notify, read, resume with context and cancel; stale updates, idle and
   busy controls, background delivery, interruption and existing producer priority.
4. History conversion, replay and matching client folds. Frozen corpora stay
   untouched. Check narrow TUI controls, web desktop and phone, light and dark,
   waiting and blocked visuals, elapsed time, evidence and retired bars.
