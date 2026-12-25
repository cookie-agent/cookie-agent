# Choosing a subagent's model and effort

Status: **implemented** (2026-12-17; the user decided D1–D9, section 11):
d1b8f478e (section 4.4), 2c3fa6e9b (sections 3–7, client protocol 4.11.0),
dccb471b5 (section 8, client protocol 5.0.0, stores version 3), and
596fde3cf (the job editors). Adds two optional arguments, `model` and `effort`, to
`delegate_subagent` and to the new-session targets of the cron and
webhook tools (section 8), and widens `list_agents`; changes every model
pick to move the model to the front of its chain rather than cut the
chain there (section 4.4); no `config.toml` change. A client protocol
bump for the new delegate request fields and the changed template
`model`, whose `variant` becomes `effort`; older clients are not
accommodated (section 10). The cron and webhook stores go to version 3.

Three parts, each shipped on its own: a picked model moves to the front
of its chain (section 4.4); `model` and `effort` on `delegate_subagent`
with the `list_agents` listing (sections 3–7); the cron and webhook
tools, their shared template field, and the stores' version 3 (section
8).

## 1. Problem

`delegate_subagent` picks only the agent. The subagent then runs on its
document's `models` chain, or, with no `models`, on its parent's. A parent that
knows a task is small (a grep, a file summary) or hard (a design review)
cannot say so: it can only pick another agent, and the agents differ in
tools and prompt, not just in model. Picking the effort is just as
impossible: `explore` runs at whatever variant its chain entry names.

The obstacle is listing. There are many models, every model has its own
variants, and an ACP agent (Claude Code, Codex) has its own model and
effort values, which cookie learns only when the agent starts. Putting all
of that into the tool's schema would cost tokens on every request and
change the cached prompt whenever a provider's catalog does.

## 2. Goals and non-goals

Goals:

- A parent can start a subagent on any connected model, and at a given
  effort, with one argument each.
- The tool's schema stays fixed: it does not grow with the number of agents,
  models, or variants, and does not change when the catalog does.
- One effort argument works for every model, native or ACP, with no fixed
  dictionary of level names: the parent says how much, the model's own
  levels say what that is.
- The parent learns what it actually got.

Non-goals:

- Changing a running subagent's model. `send_message` follow-ups keep the
  subagent's model, as they keep everything else; the user can still pick
  one from a client.
- Any other ACP config option (Claude Code's `fast`, Codex's
  `collaboration_mode`). Only model and effort.
- Jobs and webhooks that run in an existing session (`"self"`, a
  subagent): they run on that session's model, which stays the user's
  (section 8.1).

## 3. The arguments

```text
model   string, optional. For a native agent: a model key, or
        default_model, small_model, utility_model. For an ACP agent: one of
        its own model values. `list_agents` lists both. Leave it out to run
        the agent's own models.
effort  integer, optional, default -1. 0 is the model's least thinking,
        100 its most; a negative number runs each model's default level.
```

Both are fixed text: no per-agent or per-model enum. `effort` is a plain
integer and declares `default: -1`, as the tool rules ask of an optional
parameter with a fixed default. Above 100 is refused, with the range in the error.

Both apply to a **new** subagent only. They are resolved when the call is
admitted, so a bad value fails the call at once with an error that lists
what the agent takes (section 7.3), and a queued delegation later starts on
what its call asked for.

## 4. `model`

### 4.1 Native agents: any connected model (D1)

A native subagent can run on any model the runtime publishes: every
enabled model of every connected provider, not only those of the target
agent's chain. A value is one of:

- `default_model`, `small_model`, `utility_model`: the
  [default models](../engine/configuration.md#default-models) fields of
  `config.toml`, by their names there, without the `${…}` an agent
  document's `models` wraps them in ([agents](../extend/agents.md#models)).
  Each means what it means there: the field's fallback list with its
  variant. An unset field is an error naming it. `parent_model` is not
  offered; a subagent with no `models` of its own already runs its
  parent's. A model key always has a `/`, so the names never collide with
  one.
- A model key (`openai/gpt-6.2-sol`) of a live model.

This relaxes the rule that a delegated session "can be picked onto only a
model its agent's current chain lists" ([model fallback
lists](model-fallback-lists.md) section 3.1, rule 4) for the delegation
itself; a later pick by the user from a client follows the same widened
rule, so the two agree.

### 4.2 ACP agents: their own values only (D1)

An ACP subagent takes only a value of its own model option (`opus`,
`gpt-6.2-sol`), as the agent last offered it on the runtime that will run
it. Cookie's model keys and the default-model names are refused: the agent picks
its model itself and cannot run a cookie provider's model. An agent never
started on that runtime offers no known values yet; its call is accepted,
and the value is tried when the agent starts (section 5.4).

### 4.3 The chain the subagent runs on

Whatever `model` names goes to the front of the agent's chain, and every
model of the chain stays in it, in its order, behind (section 4.4):

- A model key in the agent's chain moves to the front: a chain `A, B, C`
  given `B` runs `B, A, C`.
- A model key outside the chain runs that model, then the agent's chain,
  so a model that fails still falls back to what the agent was meant to
  run on: `X, A, B, C`.
- A default-model name puts that field's fallback list in front, then the
  agent's chain without the models already in it, first wins as in agent
  documents: `small_model` = `B, D` gives `B, D, A, C`.

The child's first run freezes that chain, and later runs keep it.

### 4.4 A picked model moves to the front, for every pick (user, 2026-12-17)

Today a pick starts the chain at the picked model and drops the models
before it ([model fallback lists](model-fallback-lists.md) section 3.1,
rules 2 and 4): picking `B` from `A, B, C` falls back only to `C`. That
loses fallbacks the user configured, and a pick of the last model leaves
no fallback at all.

The rule becomes: **a run that starts on a model of a chain runs that
model first, then the chain's other models in their order.** It holds for

- `delegate_subagent`'s `model` (section 4.3);
- a user's pick for a session (`session.select_model`, a run request
  naming a model, a client's picker), which resolves against the agent's
  current chain (rule 4);
- a later run that keeps the session's chain (rule 2): the requested
  model goes to the front of the kept chain, and the kept chain's other
  live models follow in their order. A session whose model is already
  first sees no change.

Within one run nothing changes: a run that fails over walks forward
through its frozen chain as now, and its next run starts from the
session's selection by the rule above.

How it is built: the run freezes the reordered chain as its
`fallback_chain`, with `selected_suffix_start` 0. The snapshot's shape
and its validation stay as they are, so this needs no protocol or
history change; older logs keep the chains they froze.
`pinned_selections` (`crates/engine/src/policy.rs`) and the pick's chain
resolution build the reordered list instead of a suffix. A client that
shows a session's chain reads the frozen chain and shows the new order
as it is.

## 5. `effort`

### 5.1 A number across the model's own levels (D2)

There is no fixed dictionary of level names. Each model already has its
levels in order, from least to most thinking: a native model's variants in
its `variant_order`, an ACP agent's `thought_level` values in the order the
agent gives them. The clients' effort control shows exactly this order
(`crates/client_state/src/effort.rs`). With `n` levels, `effort = e` picks
the level at

```text
index = round(e × (n − 1) / 100)        ties go to the lower level
```

so every number picks the level nearest to it. With five levels, 0, 25,
50, 75, and 100 sit exactly on the first to the fifth, and the bands are
0–12, 13–37, 38–62, 63–87, and 88–100: the bottom and top levels own
half-width bands, since their points sit at the ends of the scale. With
two (`off`, `on`), 0–50 pick `off` and 51–100 `on`. A model with one
level or none runs as it would without `effort`.

Each model of the chain maps the number on its own levels, so a fallback
runs at about the same place on its own scale rather than at its default.

A negative number, which is also what an omitted `effort` means, picks
each model's default level: the native model's `default_variant`, or for
an ACP agent no effort value at all, leaving the agent's own default. The
child then runs exactly as it would have without the argument.

What counts as a level:

- A native model's variants, as the effort control lists them. A model
  whose variants are all the user's own (the control calls them
  "Variant", not "Effort") still maps over them in their declared order;
  the user who wrote them ordered them.
- An ACP agent's effort values, except one named `default` (Claude Code
  offers it first), which is the agent's own default and not a level on
  the scale.

### 5.2 No level is listed (user, 2026-12-17)

Nothing lists a model's levels to the parent: not the schema, not
`list_agents`, not an error. The number is all the parent writes, and it
needs no list to ask for less or more. Level names are not accepted
either, since nothing would tell the parent which exist. The result says
which level ran (section 7.4), which is the one place a level's name
reaches the parent.

### 5.3 What the number does not promise

The same number lands on different words on different models: 75 is
`xhigh` on Claude Code (`low`..`max`, five levels) and `high` on a model
with `low`..`xhigh` (four levels: index 2.25 rounds to 2). That is the
point: the parent says "fairly high for this model", not a word the model
may lack. The result always says which level ran (section 7.4).

### 5.4 ACP agents

The model goes to the agent's `model` option and the effort to its
`thought_level` option, as a client's `agent_options` do at
`session.create`, on top of the document's `models`. Two limits:

- cookie knows the options only from the agent's last new session on that
  runtime (`acp-agents.json`). An agent never started there has none; the
  call is then accepted, the values are tried when the agent starts, and
  one it does not take is skipped with the usual session notice, which the
  result repeats.
- The cached options are those of the agent's default model. An agent can
  offer other effort values for another model, or none. A number maps over
  the values offered after the model is set, which cookie sees only then.
  The result reports the outcome.

## 6. Inheritance, resume, and the rest

- A subagent that inherits its parent's models maps `effort` over each
  inherited model, and a `model` in the parent's chain moves to its front
  the same way (section 4.3).
- `inherit_context` and `capabilities` combine freely with both.
- The child's session records its selection as any session does: the
  client shows its model and variant, and the user can still change them.
- `list_subagents` rows add the model and level the subagent last ran on,
  so a parent can see what its children run on without reading each.

## 7. Listing: what the parent sees, and when

The listing is the token question. The schema carries none of it; the
detail is in `list_agents`, the errors, and the result.

### 7.1 The schema: fixed text only

The two descriptions in section 3 cost about 100 tokens, once, in the
cached prefix, and never change. Rejected alternatives:

- **An enum of models and levels in the schema.** Hundreds to thousands
  of tokens on every request, re-cached whenever a catalog changes.
- **Per-agent `oneOf` schemas.** Exact, but several times larger, and
  models follow `oneOf` poorly.

The number is what makes this work: a parent needs no list of levels at
all (section 5.2), only of models.

### 7.2 `list_agents`: everything, on demand (D3)

Every tool that takes `model` picks its agent from `list_agents`:
`delegate_subagent` with `for: "subagent"`, the cron and webhook tools
with `for: "cron"` and `for: "webhook"` (section 8). So every
`list_agents` call, whatever its `for` and with none, lists the models the
agents it shows can take, in full:

- **The native models once, for every native agent listed,** since any
  native agent can take any of them (D1); left out when the call lists no
  native agent. They are grouped by provider, which writes each
  provider's ID once; a model key is the provider, a `/`, and the model:

  ```text
  Native models, for any native agent here:
    default_model = anthropic/claude-opus-5-5; small_model = openai/gpt-6.2-sol;
    utility_model = deepseek/deepseek-flash
    anthropic/: claude-opus-5-5, claude-sonnet-5-5, claude-haiku-5-5
    openai/: gpt-6.2-sol, gpt-6.2-astra
    deepseek/: deepseek-flash
  ```

- **Each ACP agent's model values in full,** under the agent:

  ```text
  claude (subagent, acp) — Claude Code; runs here: yes, on runtime local
    models: default, opus, fable, sonnet, haiku, claude-fable-5-1, … (all 14)
  ```

- No effort levels, for either (section 5.2).

- Each agent's own `models:` line stays as it is, so the parent still sees
  what the agent runs on when `model` is left out.

### 7.3 Errors that list the choices

A value that does not resolve fails the call with what this agent takes:
for an ACP agent its values in full; for a native agent the models
closest to what was written (same provider, or the same name under
another provider) and a pointer to `list_agents` for the rest, since the
full list can be long.

```text
`openai/gpt-6.2` is not a connected model. Closest: openai/gpt-6.2-sol,
openai/gpt-6.2-astra. Pass one of them, default_model, small_model,
or utility_model; `list_agents` lists every model.
```

An `effort` above 100 is refused with the range: 0 to 100, or a negative
number for the default.

### 7.4 The result says what ran

The first line of the delegate result (foreground) or its start
acknowledgement (background) names the model and level the child started
on, and the number when one was given:

```text
Subagent explore_1a2b3c4d started on openai/gpt-6.2-sol at high (effort 75 of low, medium, high, xhigh).
```

## 8. Cron jobs and webhooks

The other tools that start sessions with an agent take the same two
arguments the same way: `cron_create` and `cron_update`, and
`webhook_create` and `webhook_update`, in a `new` target's template, next
to its `agent`. `cron_run` runs such a job's template and so takes them
with it. Nothing else a model calls starts a session.

```json
{"target": {"new": {"agent": "explore", "model": "small_model", "effort": 25}}}
```

This replaces the rule that an agent never names a model in a job or
webhook ([cron](cron.md) sections 3.1 and 16, [webhooks](webhooks.md) section 9):
an agent still never names a permission mode.

### 8.1 Only new-session targets

A job or webhook that runs in an existing session (`"self"`, a subagent)
runs on that session's model, which the user picked; naming `model` or
`effort` for one is refused: "a job that runs in an existing session uses
that session's model; give a `new` target to choose one".

### 8.2 Resolved at every fire (D6, user 2026-12-17)

The template stores the model and the effort as written, the effort as
its integer, and resolves both at each fire (or webhook request), exactly
as a delegation resolves them at admission: the model by section 4, the
effort over each model of the fire's chain by section 5.1. Both are
checked when the tool is called, so a bad value fails the call as it
would for `delegate_subagent`. `small_model` then follows `config.toml`
the way an agent's `${small_model}` does, and the effort lands on that
model's own levels, whatever they are by then: these jobs run for weeks,
and the names exist so they keep up.

An ACP agent that has not offered its effort values yet is no obstacle:
the number is kept, and mapped when a fire starts the agent (section
5.4).

### 8.3 A model gone by a fire (D7, user 2026-12-17)

A model the template names can disappear between the call and a fire (its
provider removed). (a) **The fire runs on the agent's own chain** and the
run session gets a notice naming the missing model, so the job still
does its work. (b) The fire fails, as a fire whose agent is gone does, and
the job is held after repeated failures ([held
sessions](held-sessions.md)). Decided: **(a)** (user, 2026-12-17): a
model is a preference, the agent is the job.

### 8.4 One model field, shared by the user and the agent (D8, user 2026-12-17)

A template already has a `model` pin: a model key and a variant, set only
by the user, from a job's editor or `cookie cron --model`. That field
becomes the template's one model choice, which the user and the agent
both write. There is no second field, so whoever writes it last decides
which model the job's sessions run:

- **Its value** is a model (a model key, `default_model`, `small_model`,
  `utility_model`, or an ACP agent's model value) and an optional
  `effort`, the integer of section 5.1 (negative, or absent, for the
  default level). It replaces the pin's `variant`: a template stores no
  level name. Empty still means the agent's own models.
- **The agent writes it** with `model` and `effort` in `cron_create`,
  `cron_update`, `webhook_create`, and `webhook_update`. In an update:
  - naming neither keeps the field as it is, as updates keep the
    template's other fields now;
  - naming `model` replaces the model, and the effort with the one given,
    or with none (the default level) when `effort` is left out;
  - naming only `effort` keeps the model and replaces the effort.
- **The user writes it** from the job's editor, which shows whatever is
  there, an agent's choice as much as the user's own, and can offer the
  three default-model names beside the model keys. **The user sees level
  names only, never the number:** the editor's level picker is the
  effort control a session's model chip uses, listing the levels of the
  model the field resolves to now, with the one the stored number lands
  on selected; the job's row in a client's list, `cookie cron list` and
  `cookie cron show` name that level the same way (`small_model · medium`).
  When there are no levels to show (an ACP agent that has not offered
  them yet), the picker shows the agent's default until it does. Only
  the tools, which a model reads, show the number (section 8.5).
  **Picking a level saves the middle of that level's band**
  (section 5.1): the integers that land on it, `lo` to `hi`, give
  `floor((lo + hi) / 2)`. With five levels the bands 0–12, 13–37, 38–62,
  63–87, and 88–100 save 6, 25, 50, 75, and 94; with two, 25 and 75.
  The middle is the number furthest from either neighbour, so the pick
  stays on the same level if the model's levels shift a little, and
  lands on the nearest one if they change more. Picking an ACP agent's
  `default` value, or the model's default level, saves no effort.
  `cookie cron` takes a level by name the same way and saves its band's
  middle.

The user already lets agents create and change jobs through the `cron`
and `webhook` permissions; a job's model is one more field of the job,
as its agent is.

### 8.5 Listing and results

`list_agents` lists the models for `for: "cron"` and `for: "webhook"`
as for every other `for` (section 7.2). A job's or webhook's tool result
and listing row show its model and effort as stored, with the level the
effort lands on today (`small_model, effort 25: medium on
openai/gpt-6.2-sol`); each fire's session shows the model and level it
ran, as any session does.

`cron_run` runs the template's model choice: its child is a delegated
session, which section 4.1 now lets run on any model. The
[cron](cron.md) record's "the model pin is not applied" for `cron_run`
goes.

## 9. Permissions and cost (D4)

Nothing new. A subagent on a costlier model spends more, but the models
are those the user connected, and the parent already spends with every
delegation. The tool description says, as Claude Code's `Agent` tool does,
to choose a costlier model or a higher effort than the agent's default
only when the task needs it. A `max_effort` cap or the model in the
`subagent` permission's resource can come later if needed.

## 10. Protocol and storage

- `DelegateInvocation` and the history's `DelegateRequestPayload` gain
  `model` and `effort`, nullable, absent in older logs, as the call wrote
  them. The resolved selection is the child's own, recorded at its
  creation as now.
- Client protocol minor bump for the two payload fields. No new history
  format: the fields are optional and older readers ignore them.
- `list_subagents` rows gain the model and level, from data the daemon
  has.
- A cron job's and a webhook's stored template (`crons.json`,
  `webhooks.json`) keep their one `model` field (section 8.4). Its model
  widens from a model key to a key, a default-model name, or an ACP model
  value, and its `variant` becomes `effort`, an integer. Both files are
  versioned (`CRONS_VERSION`, `WEBHOOKS_VERSION`, both 2), and their
  loaders parse strictly, so a version-2 pin with a `variant` would stop
  the whole file loading. Both go to **version 3**, with a converter in
  the loader as version 1 has (`crates/engine/src/crons.rs`, `read`):
  a version-2 pin's `variant` is dropped, so the job runs its model's
  default level, and the daemon logs which job lost which level (user,
  2026-12-17). The converter needs no model catalog, which the stores
  load without; mapping the variant to its band's middle would keep the
  level but need the catalog at load. The client protocol's template
  `model` changes the same way; older clients are not accommodated
  (user, 2026-12-17). Since 2026-12-24 the converter is gone: a file of
  version 1 or 2 is refused and left as it is.

## 11. Decisions (2026-12-17)

**D1: which models.** A native subagent takes any model of a connected
provider, not only its agent's chain; an ACP subagent only its own model
values. The default-model names are the `config.toml` field names,
without `${…}`: `default_model`, `small_model`, `utility_model` (user,
2026-12-17).

**D2: effort.** A number from 0 to 100 mapped over the model's own ordered
levels, as the clients' effort control orders them, with no fixed
dictionary of level names; a negative number, the default -1, runs each
model's default level (user, 2026-12-17). Ties round to the lower
level. No model's levels are listed anywhere, and level names are not
accepted (user, 2026-12-17; section 5.2).

**D3: listing.** `list_agents` lists every model and every ACP agent's
model values in full (user, 2026-12-17). Native models are listed once,
grouped by provider, with no effort levels (section 7.2).

**D1a: a picked model's place in the chain.** A picked model, by
delegation or by the user, moves to the front of the chain, and the models
before it follow it instead of being dropped (user, 2026-12-17; section
4.4).

**D4: cost control.** Nothing new beyond the tool description's advice
(user, 2026-12-17).

**D5: the top of the scale.** Taken by D2: with no fixed dictionary, a
model's top level (Codex's `ultra`, another's `max`) is simply 100.

**Cron jobs and webhooks.** Their new-session targets take `model` and
`effort` too (user, 2026-12-17; section 8).

**D6: when a job's choice is resolved.** Both at every fire; the
template stores the effort as its integer. A level the user picks in a
client is saved as the middle of its band (user, 2026-12-17; sections
8.2, 8.4).

**D7: a job's model gone by a fire.** The fire runs on the agent's own
chain, with a notice in the run session (user, 2026-12-17).

**D8: a job's model.** One field of the template, which the user and
the agent both write; the last write decides. Clients show the user level
names only, never the number (user, 2026-12-17; section 8.4).

**D9: stored pins.** The cron and webhook stores go to version 3, and
the converter drops a version-2 pin's `variant` (user, 2026-12-17;
section 10).

## 12. Tests

- Resolution, as unit tests with explicit models and levels: each
  default-model name, set and unset; a chain key; a key outside the chain and the
  chain it falls back to; an unknown key refused with the closest models;
  an ACP agent refusing a model key and a default-model name.
- The effort mapping on explicit level lists: -1 and other negatives
  (each model's default; an ACP agent's left alone); 101 refused; 0 and 100; ties to the lower
  level; one level and none; a toggle; user-only variants; an ACP list
  with `default` left out.
- The reordering (section 4.4), for a delegation and a user's pick: the
  first, a middle, and the last model of a chain; a model outside it; a
  default-model name overlapping the chain; a later run keeping a chain
  whose picked model is not first, with a model gone.
- A scripted delegation per path: the child's first run freezes the
  chosen chain and level; a queued delegation starts on its call's
  values; a fallback maps the effort on its own levels.
- ACP: the fixture agent takes the model and effort; a value it does not
  offer is skipped and the result says so; an agent never started is
  accepted.
- `list_agents` on explicit models: every native model once, grouped by
  provider; every ACP value listed; no levels; the same for every
  `for` and with none; no native list when no native agent is listed.
- Cron and webhook tools: a `new` target's model and integer effort
  stored as written and resolved at a fire, for a model key, a
  default-model name, no model, and an ACP agent with and without known
  levels; a bad value refused at the call; an in-session target naming
  either refused; a model gone by a fire running the agent's chain with
  a notice; an update naming neither, only `model`, and only `effort`;
  a user's edit replacing an agent's choice; `cron_run` applying the
  field.
- The stores' version-2 to version-3 conversion: a pin with a `variant`
  loses it and the job loads; a pin without one and a template without
  a pin load unchanged; the file is written as version 3 at its next
  change.
- The band middle a client saves, on explicit level lists: two, four,
  five, and six levels, each middle landing back on its level.

## 13. Documentation

- [Agents](../extend/agents.md): the delegation section gains the two
  arguments, the names, and the mapping.
- [Tools](../reference/tools.md): the new parameters of the delegate,
  cron, and webhook tools.
- [ACP agents](../extend/acp-agents.md): how the two map to an agent's
  options, and the first-start limit.
- [Model fallback lists](model-fallback-lists.md) section 3.1, rules 2
  and 4: a pick moves to the front instead of cutting the chain, and the
  widened pick for delegated sessions; [agents](../extend/agents.md#models)
  where it says what a session keeps.
- [Scheduling](../sessions/scheduling.md) and [webhooks](../sessions/webhooks.md):
  the two template fields, and the end of "an agent never names a model";
  the [cron](cron.md) and [webhooks](webhooks.md) records point here.
- The changelog entry.
