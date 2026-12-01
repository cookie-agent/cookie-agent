# Tools on demand where a model cannot load them

Status: **implemented** (2026-12-01), with the user's decisions in
[section 3](#3-decisions); implemented (client protocol 1.116.0, plugin
protocol 1.53.0), see
[implementation notes](#15-implementation-notes).
Builds on
[deferred tools in cookie](deferred-tools-cookie.md),
[session tool groups](session-tool-groups.md), and
[ACP agents](acp-agents.md) section 9 (the MCP bridge). The design borrows
from magpie's MCP router ([yetone/magpie](https://github.com/yetone/magpie)
at `f24bb0b`: `docs/subsystems/mcp-router.md`, "Tools on demand";
`internal/gateway/hub_ondemand.go`).

## 1. Problem

Cookie hides tools from a model only where something can load them back:

- **Native sessions** defer MCP and plugin tools on models that load tools
  natively, and offer `tool_search` to load them
  ([deferred tools in cookie](deferred-tools-cookie.md)). A model whose
  deferral capability is `Unsupported` gets every tool up front and no
  `tool_search` (that spec's decision 1, 2026-10-27).
- **ACP sessions never defer** (that spec, section 3). The bridge's
  `tools/list` hands the harness every composed tool in full
  (`bridge_tools` in `crates/engine/src/runtime/acp/mcp.rs`), and a session
  group set to `deferred` counts as `on` for an ACP agent
  ([session tool groups](session-tool-groups.md) section 9). The design
  assumes that the harness hides tools itself.

That assumption holds for Claude Code, whose tool search defers MCP tools.
It fails for any harness without one. Then every MCP server's tools, with
their schemas, go in every request the harness sends, as they do for an
`Unsupported` native model. Magpie saw the same thing in its users'
reports: one agent got 89 tools, about 38K tokens, on each request.

Two smaller costs follow from listing everything:

- **Tool-list churn.** An MCP server that reconnects, a runtime that
  attaches, or a group that is turned on changes the tool list. For an ACP
  agent, cookie sends `tools/list_changed`, and a harness that refetches
  rewrites its tools, which usually come first in its prompt cache.
- **No help with choosing.** With every tool listed, the model gets no
  summary of each group, so it has to read each tool's description to find
  what it wants.

## 2. Proposal in brief

**Where nothing can load a tool, cookie hides deferred tools behind two
tools: `tool_search`, which returns their definitions as text, and
`tool_call`, which runs one by name.** This is magpie's approach, with
cookie's existing deferral policy deciding what is hidden. It applies to:

- **an ACP agent declared `tool_search = "cookie"`**, over the MCP bridge
  (section 4);
- **a native model whose deferral capability is `Unsupported`**, in
  cookie's own requests (section 5).

A native model that loads tools natively keeps today's behaviour:
`tool_search` loads, and no `tool_call` is offered.

- **What is hidden** is what the deferral policy defers for a model that
  loads tools natively: MCP and plugin tools, minus `always_load`, plus any
  group the session sets to `deferred`
  ([deferred tools in cookie](deferred-tools-cookie.md) section 4).
- **`tool_search` is one tool with two result modes** (section 6). Where
  the model can load, it loads, as today. Where it cannot, it returns the
  matches' full definitions (name, group, description, `inputSchema`) as
  text, and the tool list never changes.
- **`tool_call {name, arguments}`** runs a hidden tool with the inner tool's
  permission check, approval, and presentation.
- **The model learns what is behind the search** from the group
  announcement native sessions already get (section 7).

A side effect: since tools that arrive mid-session are deferred, they no
longer change the tool list. An ACP harness served on demand sees a stable
list.

## 3. Decisions

Decided by the user on 2026-12-01:

- **D1. The switch is a key on the ACP agent declaration,**
  `[acp.agents.<id>] tool_search = "agent" | "cookie"`, and the same on
  `[runtimes.<id>.acp.agents.<agent>]`:
  - `agent`: the harness searches its own tools; the bridge lists every
    tool, as today.
  - `cookie`: the bridge serves tools on demand (section 4).

  It is a property of the program cookie launches. The engine never
  branches on the agent's name or kind; magpie hard-codes a list of agents
  that search, and cookie writes the value into a declaration instead.
- **D2. The default is `cookie`.** An unknown harness is more likely to
  lack tool search than to have it. The onboarding presets and the official
  agents repository write `tool_search = "agent"` for Claude Code and
  Codex (D3). The user's existing `claude` and `codex` declarations get the
  same value when this lands, as a one-time edit, not a load-time rule.
- **D3. Codex is `agent`.** Codex hides MCP tools behind its own search
  (for the models its catalog marks `supports_search_tool`).
- **D4. Hidden tools run through `tool_call`, never by adding them to a
  list.** For ACP agents with `cookie`, and for native models without
  native loading. A native model that loads natively keeps today's
  `tool_search`, which loads. Adding found tools to an ACP harness's list
  (`tools/list_changed`) was rejected: it breaks the harness's prompt cache
  on every load, Codex ignores the notification, and other harnesses are
  unknown.
- **D7. Native models without native loading are in scope** (section 5).
  This reverses decision 1 of 2026-10-27 ("no search tool without native
  loading"). That decision's reason, that such a model has nothing to load
  into, no longer holds once `tool_call` runs what `tool_search` found.
- **D8. A code mode is out of scope.** Magpie's `run_code` is a JavaScript
  sandbox that calls several tools in one step.

- **D5. No threshold.** Magpie serves tools on demand only when an agent
  would get more than 10 tools. Cookie hides deferred tools however few
  there are, as native deferral does (native decision 6). A count threshold
  would make the list flip whenever a server's tools crossed it, breaking
  the prompt cache and changing how the model reaches those tools. A user
  who wants a small server's tools listed sets its group `on` or its
  `always_load`.
- **D6. A stricter matcher,** shared by both modes of `tool_search`
  (section 8). In the "cannot load" mode a wrong match costs its whole
  schema.

## 4. ACP agents: the bridge on demand

### 4.1 `tools/list`

For a session whose agent declares `tool_search = "cookie"`, `bridge_tools`
plans deferral as for a model that cannot load (section 5.1):

- **Eager tools** are listed in full, as today: built-ins, the coding
  runtime's tools, `always_load` sources, `always_load_tools` patterns, and
  groups set to `on` for the session.
- **Deferred tools** are left out.
- **`tool_search` and `tool_call`** are listed when any tool is deferred,
  and not otherwise (native decision 9). Once listed, they stay until the
  ACP session ends, even if nothing is left to find; then `tool_search`
  answers that nothing is loadable. This keeps the list stable.
- **The session's `deferred` state counts** for this agent. The rule that
  "`deferred` is `on` for an ACP agent" (session tool groups, section 9)
  now applies only to agents declared `agent`.

Rounds and compaction folds (native section 8) do not apply. The harness
owns its context, and cookie cannot see when it compacts. The bridge lists
only the eager tools and the two stand-ins, so the list changes only when
an eager tool comes or goes.

### 4.2 Calls

- **`tool_call` goes through `bridge_call` with the inner name and
  arguments** (section 6.2). Pairing the call with the harness's own report
  of it (`bridge_call_session`, `claim_sighting`) uses the outer name
  `tool_call`, since that is what the harness reports, unless `_meta` names
  the call. The run, the subagent check (`offer_to_subagent`), and the
  record use the inner name.
- **A plain `tools/call` of a deferred tool** also runs, without going
  through `tool_call`, for a harness that lets a model call a tool it read
  about. Today `bridge_call` refuses any name not in `bridge_tools`; it
  checks against the composed tools instead, deferred ones included.

### 4.3 `initialize`

The bridge's `initialize` result gains `instructions` when the agent is
served on demand: one sentence saying that its tools are given on demand
through `tool_search` and `tool_call`. Claude Code and some other hosts
read server instructions; others ignore them, so the announcement
(section 7) is what counts.

## 5. Native models without native loading

### 5.1 The request

A model whose binding's `deferred_tools` is `unsupported`, or that is
remembered as rejecting deferral (native section 9), now gets:

- **its eager tools**, as any model does;
- **`tool_search` and `tool_call`** as ordinary tools, when any tool is
  deferred (native decision 9);
- **no deferred tool at all.** Cookie does not declare them, so oven's
  fallback (every deferred tool up front, with a warning) stays a safety
  net that cookie never triggers.

Rounds work as they do for a model that loads natively (native section 8):
the eager tools are fixed at the round's start, tools that arrive mid-round
are deferred, and the stand-ins join once, mid-round, when the first
deferred tool arrives. Nothing is ever loaded, so compaction has nothing to
fold.

### 5.2 Switching models within a session

A session may move between a model that loads tools and one that does not
(a model switch, a fallback list, or an `attempted` model whose deferral is
rejected).

- **To a model that cannot load:** tools that an earlier `tool_search`
  loaded (`loaded_tools` in the history since the last compaction) are
  declared up front, as eager tools. The history holds calls to them, and
  the model may call them again.
- **To a model that can load:** earlier `tool_call` calls stay in the
  history as ordinary calls of `tool_call`. Whether every adapter accepts a
  call to a tool the request does not declare is checked in phase 2. Where
  one does not, `tool_call` stays declared while the history since the
  last compaction holds a call to it.
- **An `attempted` model rejected mid-session** (native section 9) retries
  with the stand-ins in place of the deferred tools, not with every tool up
  front.

### 5.3 What changes in the deferred-tools spec

- Its decision 1 and the "no loader tools without native loading" rule in
  section 3 are replaced by section 5 here.
- Its section 4 ("The model defers") becomes: a tool is deferred when the
  policy picks it, whether or not the model loads natively. Only how a
  deferred tool comes back differs: loaded by `tool_search`, or run by
  `tool_call`.

## 6. The two tools

### 6.1 `tool_search`

```text
tool_search(query: string, limit?: integer)
```

The existing `builtin.loader` tool, with the same arguments, query grammar
(`select:<name>,<name>`, `+word`, keywords), and matcher. Its result
depends on whether the requesting model can load:

- **Loads** (a native model that loads natively): as today. It loads the
  matches and records `loaded_tools`.
- **Cannot load** (an ACP bridge with `cookie`, a native model without
  native loading): it returns text. The best `limit` matches (5 when
  absent, every match when 0 or less) come back in full: name, group,
  description, and `inputSchema` as JSON. Up to 15 more follow by name and
  first sentence. A `select:` query returns every tool it names in full.
  The first time it returns a tool of a group in a session, it adds that
  group's detailed instructions (`prompt_sections`), as a native first load
  does (native section 7.3). Nothing is recorded as loaded.
- **An empty query**, in both modes, lists every group with its summary
  and tool names, loading nothing. Both descriptions say so, so a model
  that lost the announcement can always get it back (section 7).
- **No match**, in both modes, says so, tells the model not to call a tool
  whose name only sounds close, and lists each group's tool names (bounded,
  as the announcement is).

Its description has two fixed texts, one per mode. The one for a model
that cannot load says that it returns definitions and that `tool_call`
runs them. Each stays fixed, so the tool list does not change when groups
change.

### 6.2 `tool_call`

```text
tool_call(name: string, arguments?: object)
```

A new base-layer tool, `builtin.loader`'s second, offered only beside
`tool_search` in the "cannot load" mode.

- **It runs a deferred tool by name.** Resolution, first match wins:
  1. the exact name;
  2. the same name ignoring case;
  3. the name without a harness's prefix for cookie's MCP server
     (`mcp__cookie__x` → `x`): a model often writes the name its harness
     showed it.
- **An unknown name** is an error that lists the deferred tools sharing a
  word with it (`memory_serch` → `memory_search`).
- **An eager tool** is run too, rather than refused: the model meant it.
- **`arguments` given as a string holding a JSON object** is that object.
  Models sometimes encode it.
- **It has no permission action of its own.** The inner tool's preparation,
  permission check, approval, background handling, and result go as they
  would for a direct call. The approval card and the transcript row show
  the inner tool. The call keeps the name the model used, `tool_call`, in
  the history, so a native request replays exactly what the model sent.
- **A tool that is off,** or that the session's rules deny, is refused as a
  direct call is: `tool_search` never lists it either.

## 7. Telling the model what is behind the search

Magpie found that a model told only how to search searched once and gave
up. The model needs the groups and their tool names.

- **Native models** get the announcement they get today
  (`availability_announcement` in `crates/engine/src/deferred_tools.rs`):
  each group's name, summary, and tool names, bounded, with changes
  appended (native section 7.2). Nothing changes for them.
- **ACP agents served on demand** get the same announcement in the ACP
  context, where it already carries `<tool_instructions>` (the appended
  system prompt, or the first message for a harness without one;
  [ACP agents](acp-agents.md) addendum of 2026-10-31). A change reaches a
  live agent as a notice ahead of its next prompt, the way
  `<machines_changed>` does, never mid-turn.
- **A harness's own compaction** can drop the notices: cookie sees only
  the compactions it asks for (`compact_acp_session`), not one the harness
  starts itself. Cookie does not resend the announcement on a guess.
  `tool_search` with an empty query lists every group (section 6.1), and
  the appended system prompt, where the harness keeps one, still holds the
  announcement as it was at the session's start.
- **Transparency:** the announcement and the notices are visible in the
  transcript, as the ACP context and `<machines_changed>` already are.

## 8. Search quality (D6)

Cookie's matcher (`search_result` in
`crates/engine/src/base_tools/loader.rs`) counts the query words found
anywhere in a tool's text. Magpie's notes record what that approach gets
wrong, such as "send an email" returning five filesystem and GitHub tools.
In the "cannot load" mode a wrong match costs more, since it comes back
with its whole schema. Proposed, for the one matcher:

- **Stop words** (a, the, to, my, …) and single letters are dropped from
  keywords.
- **Whole words or prefixes:** a keyword matches a whole word of the text,
  or the start of one when it has 4 letters or more (`issue` matches
  `issues`), not any substring (`at` in `create`).
- **A match needs most of the query:** at least two thirds of the
  keywords, one of them in the tool's name unless it has all of them. This
  avoids returning a tool with a similar name that does something else.
- **Ranking:** a keyword in the name scores 3, elsewhere 1; a query that is
  exactly a tool's name ranks first.
- **Text without spaces** (Chinese, Japanese) is split where the script
  changes, as magpie does. Anything more elaborate is left out unless the
  user asks for it.

## 9. Configuration and protocol

- **Config:** `tool_search` (`"agent"` or `"cookie"`, default `"cookie"`)
  on ACP agent declarations, in `crates/config` and its schema, documented
  in `docs/site/engine/acp.md` and `docs/site/runtimes/tools.md`.
- **Onboarding:** the presets write `tool_search = "agent"` for Claude Code
  and Codex. The ACP agent form in the web Machines view and
  `cookie onboard` gain the choice, labelled "Searches its own tools".
- **Client protocol (minor):** the runtime agent info clients already get
  gains optional `tool_search`, so the session tool groups panel can show
  `deferred` as on demand for that agent. No new events: a `tool_call` is
  recorded as an ordinary call, and announcements reuse
  `deferred_tools_announced`.
- **History:** no format change. `tool_call` is a call like any other.
- **Runtime protocol:** unchanged. The bridge is the daemon's.

## 10. Clients

- **Session tool groups panel:** a group's Deferred state means "found with
  `tool_search`" for every model and every agent served on demand. For an
  ACP agent declared `agent`, the panel keeps today's note that the harness
  decides.
- **Tools row and token estimate:** split into sent up front and on demand,
  as for native models that load (native decision 2).
- **Transcript:** a `tool_call` row shows the inner tool, with its name,
  arguments, and result as a direct call shows them. For an ACP agent, the
  harness's own row for `mcp__cookie__tool_call` pairs with it, as bridged
  calls pair today.

## 11. Phases

1. **ACP bridge on demand:** the declaration key, the plan in
   `bridge_tools`, `tool_search`'s "cannot load" mode and `tool_call` on
   the bridge, `tools/call` of deferred tools, `initialize` instructions,
   the announcement in the ACP context and its notices, the onboarding
   presets, and the one-time edit of the user's `claude` and `codex`
   declarations.
2. **Native models without native loading:** the request plan, the model
   switches of section 5.2 (with the adapter check), and the deferred-tools
   spec revised.
3. **Search quality** (section 8).
4. **Clients:** the groups panel wording, the split tools row, the
   onboarding choice.

Each phase lands on its own and is pushed after its gate.

## 12. Tests

Only those the phases need: the bridge's list for each value of
`tool_search`; a native `Unsupported` request with the stand-ins and no
deferred tool; a `tool_call` that runs a deferred tool with its
permission; the switches of section 5.2; and the matcher's rules with explicit
inputs. The existing tests that pin "ACP agents never defer"
and "no loader tools without native loading" change with them.

## 13. Documents to update on landing

`docs/site/specs/deferred-tools-cookie.md` (decision 1, sections 3 and 4),
`docs/site/specs/deferred-tools.md` (decision 1 in section 10),
`docs/site/specs/session-tool-groups.md` section 9 ("`deferred` is `on`"),
`docs/site/engine/acp.md`, `docs/site/extend/acp-agents.md`,
`docs/site/engine/deferred_tools.md`, `docs/site/reference/tools.md`
(`tool_call` and `tool_search`'s two modes), and this spec's status in
`docs/site/specs/index.md`.

## 14. Open questions

- **Which other harnesses search?** Only the default matters now
  (`cookie`), and Claude Code and Codex are set to `agent`. Magpie's notes
  say Droid, Pi, and omp search too, and Antigravity and agy load schemas
  lazily. A harness the user adds can be set to `agent` when it searches.
- **Pairing a bridged `tool_call` with the harness's report:**
  `claim_sighting` matches a call without a `_meta` call ID to the
  harness's report by tool name. Section 4.2 splits the outer name
  (pairing) from the inner one (everything else); phase 1 confirms that
  each harness's report of `tool_call` is found that way.
- **Undeclared tools in a native history** (section 5.2): phase 2 checks
  each adapter (Anthropic, OpenAI Responses and Chat, Gemini) with a
  history that calls `tool_call` while the request does not declare it.

## 15. Implementation notes

### 15.1 Phase 1 (2026-12-01)

As specified, with these additions and differences:

- **The announcement says how tools run.** `deferred_tools_announced` gains
  `via_tool_call`; its header points at `tool_call` instead of loading, and a
  change between the two wordings announces every group again. The log folds
  it (`STATE_VERSION` 12).
- **Once told, an ACP agent keeps the stand-ins** while its session has been
  announced deferred tools, so the tool list keeps its shape after the last
  one leaves.
- **Provider instructions travel in `tool_search`'s result.** The MCP bridge
  answers with the result's text alone, so they are part of it; the result
  records them under `metadata.instructed_providers`, which the log folds, so
  the next result does not repeat them.
- **Results stay within `[tool_output]`.** Definitions are given until the
  next would not fit, at least one in full; the rest are named for
  `select:`.
- **An empty query** lists the groups (the permission resource is
  `every group`).
- **The compaction tail keeps `tool_call` results.** Calls of `tool_search`
  go with the compaction, as before; `tool_call` ran a tool of its own.
- **A direct `tools/call` of a deferred tool** runs, as section 4.2 says;
  `tool_call` of a name nothing has lists tools sharing a word with it.
- **Tests:** the existing fixture agent is declared `tool_search = "agent"`,
  which keeps its tests about the full list meaning what they meant. No new
  tests were added; `cookie` mode was checked end to end with a temporary
  test against the fixture agent.

### 15.2 Phase 2 (2026-12-01)

Native models without native loading, with these differences from section 5:

- **Calls are rewritten where they are collected.** A `tool_call` becomes the
  call of the tool it names before preparation, so approval, hooks,
  presentation, and execution all see that tool, while the turn keeps the
  model's own call.
- **No special handling for switching to a model that loads** (section 5.2's
  second bullet). oven-sdk checks only that results pair with calls, and
  cookie already replays calls to tools a request no longer declares (a tool
  that left its round, another agent's turns), so `tool_call` is not kept
  declared.
- **A rejected attempt is retried with the stand-ins** in place of the
  deferred tools, as section 5.2 says; the retry publishes its tool set anew
  and dispatch goes by it.
- **A direct call of a deferred tool by name runs**, as over the bridge.
- **The tools row** lists the on-demand tools as deferred.
- **Tests:** the existing tests that pinned "no loader tools without native
  loading" were updated; those about something else keep their built-in
  groups up front, or match past the announcement.

### 15.3 Phase 3 (2026-12-01)

The matcher of section 8, with two additions: a plural keyword matches its
singular (`emails` finds `send_email`), and a name split at `_` or camel case
counts each part as a word. As section 8 leaves out more elaborate cutting, a
Chinese phrase whose words run together with filler (帮我截图) is one keyword
and finds only text holding all of it.

### 15.4 Phase 4 (2026-12-01)

- **"Searches its own tools"** is a checkbox in the web Machines view's ACP
  form and in onboarding, a row in the TUI's ACP form and onboarding, and
  `cookie onboard` asks it for another agent (`--acp-searches-tools`).
- **The web onboarding keeps a preset's `cache_ttl`** too, which it had
  dropped.
- **The tool groups menu says "found when needed"** for Deferred, which is
  true of every model and agent. There was no per-agent note to keep
  (section 10 was wrong about that), and none was added: an agent whose
  harness searches finds a deferred group through its own search.
- **Not changed:** the runtime's declaration listing still reports no
  `cache_ttl`, so editing a declaration in a client drops it. That predates
  this work.

