# Scheduling Prompts

A cron job is a prompt the daemon sends on a schedule: once after a delay,
or on a cron schedule. Each fire goes into a session that already exists or
starts a new session. You create jobs from the TUI, the web client, or
`cookie cron`; agents create them with the cron tools. The daemon keeps the
jobs in `crons.json` in its data directory, fires them while it runs, and
records what each fire did. The [cron spec](../specs/cron.md) has the full
design.

## A job

A job has an ID (`cron_` and eight lowercase letters and digits, which the
daemon assigns), an optional name (its title) of at most 96 characters, a prompt of up to 32 KiB,
a schedule, and a target. Lists show the name, or the start of the prompt
when the job has none.

### Schedules

A schedule is one of:

- **A cron expression:** five fields, minute, hour, day of month, month, and
  day of week, with `*`, lists (`1,15`), ranges (`1-5`), and steps (`*/15`);
  months and days may be named (`jan`, `mon`), and both 0 and 7 mean Sunday.
  When both day of month and day of week are restricted, either one matching
  fires, as in Vixie cron (`0 8 13 * 5` fires on the 13th and on every
  Friday). An expression that can never match, such as `0 0 30 2 *`, is
  refused.
- **A delay:** `in` and a whole number with `s`, `m`, `h`, or `d`, from `1s`
  to `365d`, such as `in 20m`. The daemon turns it into the time it fires
  at once, and the job fires once.

Cron times are the **daemon host's local time**. Daylight saving time is
handled as it comes: a time skipped by the spring change fires as much later
as the clock jumped (02:30 at 03:30), and once only where that is a time the
job runs anyway. A time that occurs twice in autumn fires the first time
only, unless the job runs every hour: then it runs through the repeated hour
too, so `0 * * * *` still runs once an hour.

The clients read a schedule plainly beside the expression: `every day at
03:00`, `every Monday to Friday at 09:00`, `every 15 minutes`, `on the 1st of
every month at 08:00`, `once at 2026-10-23 03:00`.

### How many times it runs

`max_runs` limits a cron schedule's fires: a whole number, where 0 or less
means no limit. **It defaults to 1**, so a job fires once unless it says
otherwise. A delay always fires once.

A job that has delivered `max_runs` fires, or a one-shot that has fired, is
finished:

- a job **you** created stays, disabled with the reason `finished`, until you
  delete it or enable it again (which starts its count over; a one-shot whose
  time has passed needs a new schedule first);
- a job **an agent** created is deleted.

A job without a limit runs until it is disabled or deleted.
There is no other expiry.

### Targets

A job's target is chosen when it is created:

| Target | Each fire |
|---|---|
| A session | Sends the prompt into that root session |
| A subagent's session | Sends the prompt into that delegated session, which reports its turn to its parent as every subagent turn does |
| A new session | Creates a new root session from the job's template and sends the prompt as its first input |

You can target any session. An agent can target only its own session or a
session below it (one of its subagents'); anything else is refused whatever
its rules say.

### Steer or queue

A job that fires into a session has a **delivery**:

- `queue` (the default): the prompt starts the session's next run when it is
  idle, or waits for the running turn to end;
- `steer`: the prompt joins the running turn; on an idle session it starts a
  run.

Either way the prompt runs with the session's current agent, model, and
permission mode. A session that has paged out is loaded again by the fire.
While an enabled job has a next fire, the session it targets counts as
waiting (`waiting on: scheduled job` in the session list), and a subagent
with such a job keeps its parent waiting. A disabled or finished job counts
for nothing, and a job never keeps a session in memory.

The model sees a fire marked as a scheduled job, never as you:

```text
<scheduled_job cron="cron_k3v9q2xa" title="Nightly dependency check" fired_at="2026-10-23T03:00:00+02:00">
Check for outdated dependencies and open a summary.
</scheduled_job>
```

A fire is not user input: it never answers an approval and never counts as
consent.

### New sessions

A new-session job carries a **template**: the agent each run session starts
with (and its preset), the permission rules added to it as a
[session overlay](../extend/agents.md#session-permission-overlays), its
runtime attachments and working directory, and its project. When you create
the job from the TUI or the web, the agent, its preset, and the project start
as the current session's, and the attachments are what a new session gets
(`global` and the daemon's default runtimes); a model and a permission
mode are yours to add. An agent's job takes the creating run's agent and the
creating session's attachments and project, and may name a model and an
effort (below). The
template is checked when the job is saved, as `session.create` would check
it, and again at each fire.

Each run session:

- runs an agent that can run as a root (`primary` or `all` mode);
- starts in the permission mode **`auto-approve-n`** unless you chose
  another: the approval reviewer decides each `ask`, and what it would pass
  to you is rejected, so an unattended run never waits on you. Only you can
  set a job's mode, from a client; agents cannot, and the tools have no mode
  parameter;
- runs the agent's own models unless the template names a model. The
  template has one model field, a model (a model key, `default_model`,
  `small_model`, `utility_model`, or an ACP agent's own model value) and an
  optional effort from 0 to 100 laid over the model's own levels; you set it
  from a client and an agent sets it with `model` and `effort` in a `new`
  target of `cron_create` or `cron_update`, as `delegate_subagent` takes
  them. Whoever writes it last decides. It is checked when it is set, and
  resolved at every fire and at every later run of the session it made, so
  `small_model` follows `config.toml` and the effort lands on the model's
  levels as they are then. Picking another model in that session drops the
  job's. A model that is gone
  by a fire runs the agent's own models, and the run session says so. A job
  that runs in an existing session uses that session's model and takes
  neither argument. In a client you pick the model from a list (the agent's
  own models, `default_model`, `small_model`, `utility_model`, or a model
  key; an ACP agent's own models for an ACP agent) and a **level** by name
  (`low`, `medium`, ...) from the same control a session's model chip uses,
  for the model the field resolves to now. You never see the number: picking
  a level saves the middle of that level's band, and the lists and `cookie
  cron show` read the job back as `small_model · medium`. Changing the model
  keeps the saved number, which lands on the new model's levels;
- is titled `<name or the prompt's start> · <local time of the fire>`, which
  you can rename as usual;
- appears in the session list with a clock mark, and records the job and the
  fire that started it. It is an ordinary session
  otherwise, and stays when the job is deleted.

Because the creator adds the template's rules, a job can do more than the
session that created it: an agent allowed to create new-session jobs can
start sessions of any agent with any rules. Grant `cron` on `new` to a
subagent with that in mind ([Permissions](#permissions)).

### Threads

A new-session job with a **thread key** reuses its sessions instead of
starting one at every fire. The key is a time format, as `strftime` takes
it, applied to each fire's scheduled time in the daemon host's local time:

| Thread key | Sessions |
|---|---|
| `%Y-%m-%d` | one a day: an hourly job adds to today's session |
| `%G-W%V` | one per ISO week |
| `%Y-%m` | one a month |
| `main` (no `%`) | one for every fire, made again if you delete it |

The first fire with a key creates the session, titled `<name> · <key>`; later
fires with that key go into it with the job's delivery, `queue` (the default)
or `steer`, as an in-session job's do. A fire is then skipped only while the
job's previous prompt still waits in its thread, never because the thread is
busy. A run now goes into the thread of the moment. Deleting a thread's
session forgets it, and the key's next fire starts a new one. The job lists
its threads, at most 1,024, the least recently used forgotten first.

### Thread prompts

A new-session job may carry a **thread prompt**: instructions each session it
creates gets once, as a plain user message, before the first fire's
`<scheduled_job>` and in the same run. The job's prompt is then what each
fire adds. A long thread is compacted now and then, which folds its first
message into a summary, so the thread prompt is sent again before the first
fire after each compaction. An ACP agent's session gets it only at the start:
cookie does not see the agent's own compactions. Clients mark the message as
coming from the job. Instructions that must hold in every request belong in
the agent's own document instead.

### Session titles

A new-session job's sessions are titled `<name> · <key>`, or
`<name> · <time of the fire>` without a thread key. Its **title**
(`cookie cron create --title`, at most 96 characters of plain text) takes
the name's place: `--title "Standup"` gives `Standup · 2026-11-13`.
**`--title-auto`** leaves each session untitled instead, for the
[automatic title](../engine/sessions.md#session_title) to name after its first turn;
it does nothing while `[session_title] generate_on_first_turn` is off.

## Firing

### Skips and missed fires

A fire is **skipped**, and recorded with the reason, when:

- the job's previous prompt into its session has not been delivered yet
  (`previous fire not delivered`);
- a new-session job's previous run session is still running (`previous run
  still running`), unless the job has a thread key;
- `[cron] enabled = false` holds (`firing turned off`);
- the daemon stopped between recording a fire and delivering it
  (`interrupted`);
- the target session is [held](held.md) (`session held`).

A fire missed while the daemon was down runs late only within a **grace
period**, `[cron] missed_grace` (10 minutes unless set; see
[Cron jobs](../engine/automation.md#cron)), so a restart or an upgrade does not lose
the fire it fell on. When the daemon starts, a job's latest missed fire
within the grace fires once, right away; the fires before it, or all of
them when the latest is older than the grace, get one history entry,
`skipped: daemon was down`, with the number of fires missed, and the job
moves to its next future time. Each fire happens exactly once, even across
a restart or two daemons sharing a data directory.

### Failures

A fire **fails** when it cannot start (the agent is missing or disabled, no
model is available, a runtime is offline, or the session cannot be created)
or when the run it led to ends `failed`. A fire's outcome is the run its
prompt lands in: a steered prompt succeeds or fails with the turn it joined,
a queued one with the run that takes it.

After `[cron] max_consecutive_failures` failures in a row (see
[Cron jobs](../engine/automation.md#cron)), which a job can override, the job is
disabled with the reason `failed <n> times in a row`. A completed run resets
the count; a cancelled run and a skip change nothing. Enabling the job again
resets the count. A failed fire does not count toward `max_runs`.

### History

Each job keeps its last `[cron] history` fires. Older fires stay while pending
or awaiting a run’s end. An entry has the scheduled
time and the time it fired, the session it went to and the run it started or
joined, its outcome (`delivered`, `skipped` with the reason, or `failed` with
the error), and how that run ended. The clients show it newest first.

### Running a job now

You can fire a job at once from any client (`cron.run`): it is delivered as
its schedule would deliver it, a new root session for a new-session job (its
current thread for one with a thread key), and
recorded as `run now`. A run now counts toward neither `max_runs` nor the
failure count, moves nothing else, and fires even with `[cron] enabled =
false`. It still obeys the skips: a run now of a job whose previous prompt is
still waiting is recorded as skipped.

An agent runs a job now with `cron_run`, the way it delegates: a new-session
job without a thread key runs as a **subagent of the caller** with the job's agent, rules, and
attachments, in the foreground (waiting for the result) or in the background
(reporting when done), and counts against the caller's delegation depth. The
job's agent need not be one the caller may delegate to. An in-session job
fires into its session as scheduled, and a job with a thread key into its
current thread.

### The prompt cache

A job that fires into an idle session after its prompt cache expired makes
that session cache its whole context again. With
`[context_compaction.cache_expiry] mode = "scheduled"`, the daemon compacts
such a session shortly before its cache expires, so the fire caches a
shorter context; see
[Before the cache expires](compaction.md#before-the-cache-expires).

### Deleting

Deleting a session deletes the jobs that target it or any session in its
tree. Deleting a project deletes its sessions with their jobs, and the
new-session jobs whose template names the project. Deleting a job keeps its
run sessions.

## Managing jobs

### Terminal UI

`/cron` opens the cron panel: each job with its name, schedule and its plain
reading, next fire, target, state, and the outcome of its last fire; under
it, the selected job's details and history. Its actions, create, edit,
enable or disable, run now, and delete, are keys and buttons. `/cron new`
from the command panel creates a job that fires into the session on screen.
A job is written as a short form in your editor. Run sessions have a 🕒
mark in the session picker.
See [Terminal UI](../clients/tui.md#scheduled-prompts).

### Web

**Schedules** in the sidebar opens **Scheduled prompts**, with the same list,
details, history, and actions. In a session, **Schedule a prompt** in the ⋮
menu creates a job that fires into it. A run session's clock mark in the
session list opens its job. See [Web](../clients/web.md#schedules).

### Command line

```sh
cookie cron create --name "Nightly dependency check" \
  --prompt "Check for outdated dependencies and open a summary." \
  --schedule "0 3 * * *" --max-runs 0 --agent builder
cookie cron list
cookie cron run cron_k3v9q2xa
```

`cookie cron` talks to the daemon like `cookie memory`; for a remote one
pass `--url wss://host/ws --token <token>`. See
[`cookie cron`](../clients/cli.md#cookie-cron).

## Agents and the cron tools

The `global` runtime offers the cron tools, `cron_create`, `cron_list`,
`cron_update`, `cron_delete`, and `cron_run`, plus `list_agents`, which lists
the agents a new-session job may run with their models (every native model
once, each ACP agent's own values) and starting rules.
Their arguments and descriptions are in the
[tools reference](../reference/tools.md#cron-tools). An agent's `target` is
`"self"`, a subagent's handle, or `{"new": {…}}`.

### Permissions

The tools are checked under the `cron` action, whose resource is the target
kind of the job a call touches: `root`, `subagent`, or `new`. One action
covers listing, creating, editing, enabling and disabling, deleting, and
running:

| Run | Default without a `cron` key |
|---|---|
| Root, any agent but an internal one | `cron: allow` |
| Delegated | none: the tools are hidden |
| Internal agent | none |

An agent manages every job its rules allow, its own or not; `cron_list`
shows only the jobs whose kind its rules allow or ask for. To let a subagent
schedule prompts into its own session and the sessions below it, but not
start new sessions:

```yaml
permissions:
  cron:
    subagent: allow
```

A session rule in `/permissions` works the same way for one session tree:
`cron: deny` there hides the cron tools for that session, and `cron:
{"new": deny}` keeps the others. See
[Cron permissions](../extend/agents.md#cron-permissions).
