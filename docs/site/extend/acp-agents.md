# ACP agents

External coding agents, such as Claude Code, Codex, and Antigravity CLI, can take
a session's turns, or a subagent's, as cookie agents. Cookie drives them over
the [Agent Client Protocol](https://agentclientprotocol.com) (ACP): cookie is
the ACP client, the external agent the ACP agent. Cookie speaks ACP version
2, and version 1 to an agent that speaks only that. The agent keeps its own
conversation, model, file tools, and shell; cookie renders its turns, decides
its permission requests with your rules, offers it cookie's own tools (memory,
cron, delegation, MCP servers), and keeps the session's history as for any
other agent.

A *runtime* hosts each agent: the daemon's own `local` runtime, a runtime the
daemon starts over ssh, or a runtime that dials in, such as one on a lab
machine or the one a TUI or web client offers. The runtime starts the agent on
its own machine, with that machine's credentials, and relays its messages to
the daemon over the runtime connection; the agent's host needs no route to the
daemon. The [ACP agents spec](../specs/acp-agents.md) has the design, and
[ACP v2](../specs/acp-v2.md) the port to version 2.

## The quick way: onboarding

Onboarding (`/onboard` in the TUI, Settings › **Set up Cookie** on the web,
or [`cookie onboard --acp claude`](../clients/cli.md#cookie-onboard)) links
Claude Code, Codex, or Antigravity CLI in one step: it fills in the command
from the daemon's presets, declares the agent on every machine or on the
daemon's machine only, and can start it once to check it works. The sections below
are what it writes, for setting agents up by hand or changing them later;
the [agents panel](../clients/tui.md#the-agents-panel) (`/agents` in the
TUI, the Agents view on the web) customizes, turns off, and resets them.

## Before you start

On the machine that runs the agent:

- Install the agent and log in to it there, as you would to use it in a
  terminal: `claude` and its `/login`, `codex login`, or `agy` (`agy acp
  --login` on a machine without a browser). Cookie runs no login flow; it
  uses the credentials already on that machine.
- Install its ACP adapter, or let `npx` fetch it: Claude Code speaks ACP
  through `@agentclientprotocol/claude-agent-acp`, and Codex through
  `@agentclientprotocol/codex-acp`. Both speak ACP v2. `npx` needs Node.js on
  that machine's `PATH`, as the runtime sees it. Antigravity CLI needs no
  adapter: `agy acp` is its ACP server.
- **ACP v1 agents** work through a translator, such as `agy acp`, which
  speaks only v1. Cookie offers v2 at `initialize`; an agent that answers
  v1 is spoken to in v1, and its turns, steering, questions, and
  cancelling work as with a v2 agent. v1 cannot say when work the agent
  started on its own (after a background command, say) has ended, so
  cookie ends that run once the agent has been quiet for 10 seconds (two
  minutes while one of its calls runs); later updates start a new run. Cookie
  asks a v1 agent for the extensions v2 made standard (subagent sessions,
  notices, compaction, command output), so an agent that has them, such as
  Claude Code's adapter in its v1 mode, shows its subagents and commands as
  in v2. The [ACP v1 agents spec](../specs/acp-v1-agents.md) has the
  details.
- `cookie` must be on that machine: the MCP bridge that offers cookie's tools
  to the agent is `cookie runtime mcp-bridge`. A runtime always has it, since
  it is `cookie runtime`.
- No model provider is needed: a daemon whose only agents are ACP agents
  runs them, from the TUI, the web client, and `cookie run -a <agent>`.
  Without a provider's `small_model`, a session the agent does not name
  stays untitled, and the setup banner can be dismissed with **Not now**.

## On the daemon's machine

Declare agents under `[runtimes.local.acp.agents.<agent>]` in
`~/.cookie-agent/config.toml`:

```toml
[runtimes.local.acp.agents.claude]
command = ["npx", "-y", "@agentclientprotocol/claude-agent-acp"]
description = "Claude Code"

[runtimes.local.acp.agents.codex]
command = ["npx", "-y", "@agentclientprotocol/codex-acp"]
description = "Codex"

[runtimes.local.acp.agents.agy]
command = ["agy", "acp"]
description = "Antigravity CLI"
```

The daemon lists them as `claude`, `codex`, and `agy`, the keys of their
declarations, as soon as the configuration is applied: a changed `acp`
table reaches its runtime at once. Pick one in the agent picker of the TUI (`/agent`) or the
web client (the agent chip) for a new session, and send a message: the daemon starts the
agent's process on the first turn, opens an ACP session in the session's
workspace, and shows the agent's reply, thoughts, tool calls, and plan as
they stream.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `command` | array of strings | required | The program and its arguments, run without a shell on the runtime's machine, in its home directory. On Windows, a bare program name also finds a `.cmd` or `.bat` launcher on `PATH`, such as `npx`'s. |
| `env` | table of strings | `{}` | Variables merged over the runtime's environment. |
| `description` | string | `""` | Shown where the agent is listed when its daemon document gives none. |
| `enabled` | boolean | `true` | A disabled agent is listed as unavailable. |

[Runtimes: ACP agents](../runtimes/tools.md#acp-agents) has the rules for
IDs, availability, and processes.

## On a machine the daemon reaches over ssh

A [runtime template](../runtimes/templates.md#example-a-repository-on-another-machine-over-ssh)
declares its agents in the daemon's `config.toml`, next to its command. They
run on the remote machine, with its credentials:

```toml
[runtimes.labpc]
command = ["ssh", "-o", "BatchMode=yes", "labpc", "cookie", "runtime", "serve", "--stdio"]
startup_timeout_ms = 20000

[runtimes.labpc.acp.agents.codex]
command = ["npx", "-y", "@agentclientprotocol/codex-acp"]
env = { CODEX_HOME = "/home/ada/.codex" }
description = "Codex on labpc"
```

The agent is `codex`, run on `labpc` by a session that attaches `labpc` (a
`labpc` workspace); the daemon starts the runtime when the session first
uses it. See [Which runtime runs it](#which-runtime-runs-it).

## On a machine that dials in

A [runtime that dials in](../runtimes/dial-in.md) hosts the agents of its
table in the daemon's `config.toml`: a `[runtimes.<id>]` without `command`,
named after the ID it dials in with, exactly where its MCP servers go. The
command runs on the lab machine:

```toml
# ~/.cookie-agent/config.toml on the daemon's machine
[runtimes.lab.acp.agents.claude]
command = ["npx", "-y", "@agentclientprotocol/claude-agent-acp"]
description = "Claude Code on the lab machine"
```

```sh
# On the lab machine: dial in as `lab`.
cookie runtime serve --daemon ws://laptop:7419/ws --id lab --token <token>
```

The agent is `claude`, which a session that attaches `lab` runs on the lab
machine while the runtime is connected. A change to the table reaches the
connected runtime at once, so adding an agent needs no restart. To keep it
connected, run it as a [service](../runtimes/service.md).

## On every runtime

To offer an agent on every runtime without declaring it on each, declare
it once under `[acp.agents.<agent>]`:

```toml
[acp.agents.claude]
command = ["npx", "-y", "@agentclientprotocol/claude-agent-acp"]
description = "Claude Code"
```

Every runtime but `global` offers it, and runs it on its own machine, so
the command must work there. A runtime's own declaration of the same key
replaces it on that runtime: give it another command there, or leave it off
with `enabled = false`:

```toml
[runtimes.labpc.acp.agents.claude]
command = ["npx", "-y", "@agentclientprotocol/claude-agent-acp"]
enabled = false
```

In the web client, the Agents view lists these under **ACP agents on
every runtime**, below the agent documents, where **ACP agent** adds one.
In the Machines view, each runtime's card shows the ones it offers with an
`every runtime` badge, and **Turn off here** writes that runtime's own
declaration with `enabled = false`.

## Which runtime runs it

An agent's ID is the key of its declaration, whichever runtime declares it:
`[runtimes.local.acp.agents.claude]` and `[runtimes.lab.acp.agents.claude]`
both offer the one agent `claude`. A session runs it on one runtime, its
**host**
([ACP agents across several machines](../specs/acp-several-runtimes.md)):

- **Where you choose.** When more than one runtime offers the agent, the
  agent picker offers it once for each: the web's agent sheet lists **on
  local** and **on lab** under `claude`, and the TUI's picker has a row for
  each. A runtime the session does not attach yet is attached at its home
  when the session starts or the choice is made. The agent chip (web) and
  the composer's title (TUI) read `claude · on local`, and the permission
  mode shows the agent's own mode by its name (`Auto`).
- **Without a choice,** the first attached runtime, in attach order, that
  offers the agent and can run it. A session that attaches `local` (the
  default for a new session) runs `claude` on the daemon's machine. With no
  attached runtime offering it, the clients pick the first that can run it,
  and the daemon attaches it.
- **It never moves.** Once the agent has started, its runtime cannot be
  detached and no other can be chosen for it: ``runtime `local` runs
  `claude` for this session, so it cannot be detached``. To run it elsewhere,
  start a new session. A runtime that is away refuses the turn rather than
  sending the agent to another. Before the agent starts, the choice is
  free, and detaching the chosen runtime goes back to the default.
- **Other runtimes that offer it** attach and detach like any: a session can
  attach `lab` while `claude` runs on `local`, and reach `lab` through
  cookie's tools (see [Several machines](#several-machines)).
- A subagent runs it on the first of its runtimes that offers it: its
  parent's, or the capabilities its delegation names, in order.
- The agent works in the session's first workspace on that runtime (the
  runtime's home without one). The session's other workspaces on the same
  machine reach an agent that supports it (`additionalDirectories`) as
  extra workspace roots, when its session starts or resumes: attach
  `local` at two folders and the agent may work in both. Workspaces on
  other machines are reached through cookie's tools.

`list_agents` shows an agent's runtimes and whether it runs in the calling
session, and `list_runtimes` names the ACP agents each runtime offers.

## Cookie settings: the daemon-side document

Cookie settings come from an agent document of the agent's ID in the
daemon's agents directory, never from the runtime, so a runtime cannot grant
itself permissions. Every runtime that offers the agent shares it:

```yaml
# ~/.cookie-agent/agents/codex.md
---
description: Codex on labpc, for refactors
mode: all
models: [{ model: "gpt-5", variant: "high" }]
acp:
  mode: auto
tool_groups:
  "mcp:*": off
  "mcp:exa": on
permissions:
  read: allow
  write: { "${workspace_dir}/*": allow, "*": ask }
  bash: { "git *": allow, "*": ask }
  web_fetch: allow
  mcp: { "exa_*": allow }
  memory: allow
---
You review changes for this project before they are committed.
```

- **Optional.** Without it, the agent follows the `_acp`
  [template](agents.md#templates): yours in `agents/_acp.md` when you wrote
  one, else the official one. It gets the template's mode, rules, and
  prompt, and the first offering runtime's description. The official
  template allows reads, edits inside the session's workspace, and
  read-only commands such as `git status`, and asks for everything else;
  its prompt is the reference document below, without the harness's name.
  With official agents off (`[agents] official = false`) and no
  `agents/_acp.md`, the agent has mode `all`, the rules every agent gets
  for actions it names no key for, the ACP default `web: off`, and no
  prompt.
- **Change only some keys** with `inherit: ../official_agents/_acp.md`
  (or `inherit: _acp.md` for your own template): the rest follows the
  template as it is refreshed.
- **`acp`** marks the document as the agent's; `acp: {}` is enough. `mode`
  picks the mode its sessions start in (else the agent's `auto` mode, else
  its default), and `config` sets its other config options by ID, such as
  Claude Code's `fast`; an unknown option or value is reported in the
  session and skipped.
- **`models`** picks the agent's model and effort, as a fallback chain
  over the agent's own values (not cookie's model keys): each entry's
  `model` is a value of the agent's model option and its `variant` one of
  its effort option, or `null` for the agent's default effort. For Claude
  Code, `models: [{ model: "opus", variant: "high" }, "sonnet"]`. The
  first entry whose model the agent offers applies when its session
  starts; when none does, the session says so and the agent keeps its own.
  The model and variant pickers show each value's ID, dimmed beside its
  name: the ID to write here. `models` beats `acp.config` for the model and effort
  (the configuration status says so when both set one), and a draft's or
  session's own choice beats `models`. `${default_model}` and the other
  variables name cookie's models, so an entry naming one is skipped with a
  configuration diagnostic.
- **A document without an `acp` block** of the same ID is the daemon's own
  agent: it keeps the ID, the runtimes' declarations are ignored, and the
  configuration status (`cookie config status`, the TUI's `/config`, the
  web's configuration page) says so.
- **The body** goes with the first prompt of each of the agent's ACP
  sessions (see [What the first prompt carries](#what-the-first-prompt-carries));
  an empty body sends nothing. Cookie adds no preamble of its own: tell the
  agent what it is and how to work with cookie here, as the
  [reference document for Claude Code](#a-reference-document-for-claude-code)
  does.

[ACP agent documents](agents.md#acp-agent-documents) lists every key.

### Several documents over one agent

One declaration can serve several documents, each its own agent with its
own permissions, mode, `tool_groups`, and body. `acp.agent` names the
declaration a document runs; without it, a document runs the declaration
of its own ID:

```yaml
# ~/.cookie-agent/agents/claude-review.md
---
description: Claude Code, read-only reviewer
mode: subagent
acp:
  agent: claude          # a [runtimes.*.acp.agents.claude] declaration
  mode: plan
permissions:
  read: allow
  write: deny
  bash: { "git diff *": allow, "*": ask }
---
You review the change you are given and report findings; you do not edit.
```

- **The document's ID is the agent's.** `claude-review` is listed, picked,
  delegated to, and scheduled by that ID, on the runtimes that declare
  `claude`; the pickers say `claude on local`, and `list_agents` adds
  `acp agent: claude`.
- **The declaration stays an agent** of its own ID while no document has
  that ID; a `claude.md` with `enabled: false` hides it and leaves the
  documents over `claude` running. A `claude.md` whose `acp.agent` names
  another declaration takes the ID, and the configuration status says the
  `claude` declaration is ignored.
- **One process.** The documents over a declaration share its agent process
  on each runtime, each cookie session with its own ACP session, and share
  what the agent offered there (its models and options in the
  pickers). Switching a session to another document starts a new ACP
  session, and so does changing a document's `acp.agent`.
- **`command` and `env` stay with the declaration**, so documents cannot
  change them; a different environment (another `CLAUDE_CONFIG_DIR`) is a
  second declaration.
- A document whose `acp.agent` no runtime declares yet is no agent until
  one does; the configuration status says so.

### A reference document for Claude Code

The agent learns from the document's body that it runs inside cookie and
which of cookie's tools to prefer over its harness's own. The official
`_acp` template carries this body already, so most setups need no document
at all; write your own only to replace it. This one names Claude Code as the
harness:

```markdown
---
description: Claude Code
mode: all
models: [{ model: "opus", variant: "high" }]
acp: {}
permissions:
  read: allow
  write: { "${workspace_dir}/*": allow, "*": ask }
  bash: { "git status*": allow, "git diff*": allow, "*": ask }
  memory: allow
  subagent: { explore: allow, worker: allow, "${agent_id}": allow }
---
You are an agent in cookie agent, running in ACP mode: cookie drives you
over the Agent Client Protocol, and your actual harness is Claude Code. The
user talks to you through cookie (its terminal UI, web client, or CLI,
possibly from another machine), and cookie records this conversation.

Guidelines:

- Cookie's tools come from the MCP server named `cookie`. Your harness's
  own tools stay available, but when a cookie tool covers the same job, use
  the tool provided by cookie. The exception is reading files, editing
  them, and running commands on the machine your harness runs on.
- Keep durable notes in cookie memory (memory_search, memory_read,
  memory_write), not in your harness's own memory or notes files.
- Schedule follow-ups with cookie's cron tools.
- Start subagents with cookie's `delegate_subagent` when it is offered,
  never with your harness's own subagent tool (such as Claude Code's Agent
  or Task tool). Among its subagents, pick the one that is your own agent
  (the same harness as you, such as `claude` for Claude Code) unless the
  user asks for another. Cookie's subagents report back to you and take
  your messages, and the user can watch and steer them.
- Without `delegate_subagent`, start no subagents unless the user
  explicitly asks. Then use your harness's own, and remember that cookie
  cannot prompt them once they start. Talk to them with your harness's own
  tools, and have them run long work with their harness's own background
  tools.
```

Save it as `~/.cookie-agent/agents/claude.md`: every runtime that offers
`claude` shares it.

## What the first prompt carries

The first prompt of each of the agent's ACP sessions carries, before your
message and in the order a model's system prompt has them, each part left
out when it is empty:

1. the agent document's body;
2. the machines block a model's system prompt has
   ([machines on demand](../specs/machines-on-demand.md) section 5.4): every
   machine the session attaches, with its directory and the tools it
   offers (less the groups that are off), each tool's default machine
   marked; the agent's own machine marked `builtin_tools="true"`; and a
   paragraph saying its harness's own tools reach only that machine and
   working directory, to prefer them there, and to use the `cookie` MCP
   server's tools with their `machine` argument for every other machine
   (with `transfer` for files between machines when it is offered). With
   only its own machine attached, the paragraph says where its tools run
   and, when it may attach machines, how it reaches one it attaches. A
   session in a [project](../concepts/projects.md) also names the project
   here;
3. in a root session, how to give the user a file in a reply with an
   `<attach …/>` tag (see
   [System prompt](../reference/system-prompt.md#attachments)), then how to
   end a turn with no reply, `<no_reply/>` (see
   [Silent replies](../reference/system-prompt.md#silent-replies)); a
   subagent's turns go to its parent, so it gets neither;
4. the tool instructions cookie would give a model for the tools the agent
   is offered over the [bridge](#cookies-tools-for-the-agent-the-mcp-bridge),
   after the tool groups and the rules (`<tool_instructions provider=...>`
   sections, such as memory's: how memory is included, and the rubric for
   writing it when a write tool is offered);
5. the skills a model would see (one `- name: description` line each, under
   a line saying cookie's `skill` tool loads them), when the agent is offered that tool
   over the bridge, with the same rules a model's listing follows (a
   skill that is off, or one that opts out of model invocation, is left
   out);
6. the session's memory as a model would see it at the start of a session
   (the `# Memory` reminder), as it is when cookie starts the agent's
   session.

After another agent's turns, the first prompt also carries a summary of
the session ([switching agents](#switching-agents)).

`AGENTS.md` is not sent: the agents read it themselves. The prompt carries
these again when cookie has to start a new ACP session because the agent
lost the one it had (or a fork or revert before its first reply starts
over), and not when it resumes, loads, or forks one, since the agent
remembers them there. Later prompts carry only the input, so a change to
the agent's skills, tool instructions, or memory reaches it with its next
new ACP session (its memory tools read memory as it is now). The one
exception is the session's machines: when one was attached or detached
between the agent's turns, outside a run, the next prompt starts with a
`<machines_changed>` block holding the machines block as it stands now,
and the session shows what the agent was told. Likewise a session given its
context before cookie had [silent replies](../specs/silent-replies.md) gets
the no-reply block once, as a `<no_reply_available>` note. A machine the agent attaches
itself with `attach_machine` is described in that tool's result, which also
says that its own tools do not reach it.

An agent that takes a system prompt (`sessionCapabilities.systemPrompt`;
Claude Code and Codex do) gets these as one instead, appended to its own
instructions when cookie opens its session, and the first prompt carries
only your message, so an agent that names its session after its first
message (Codex) names it after yours. Its system prompt is not part of its
conversation, so cookie sends the same one again whenever it resumes or
forks the agent's session. The transcript shows what was sent either
way: its pinned system prompt row shows the parts before the memory
(`appended system prompt · claude`, or `system prompt (sent as user
message) · claude` for an agent without one), and the memory row shows
the memory.
An agent's title that only repeats the start of what cookie put ahead of
your first message names nothing: the session keeps cookie's title. So
does a title that is the session's own with ` (fork)` after it, which
Claude Code gives the conversation cookie forks for it after a revert.

## Switching agents

A session can change its agent between runs, between native agents and ACP
agents alike. When a **native agent** takes over, it uses the ACP agent's
latest recorded compaction summary and the turns after it. If no ACP
compaction was recorded, it reads the history as usual. The full transcript
is still visible to you. If the context is too long or the ACP
agent compacted without giving Cookie a usable summary, Cookie asks a copy
of the outgoing conversation for a fresh summary. If that fails or the
native model still says the context is too long, the run stops with an
error. See [the handoff spec](../specs/agent-switch-handoff.md#15-acp-native-use-the-acp-compaction).

An **ACP agent** reads only its own conversation, so when the turns before
its run were another agent's (a native model's, or another ACP agent's),
cookie hands it the session ([agent switch handoff](../specs/agent-switch-handoff.md)):

1. **A summary.** Cookie makes a checkpoint that summarizes all of the
   session, keeping no recent messages; what it summarizes ends before the
   message the new run takes. A checkpoint that already summarizes
   everything, with nothing since, is used as it is.
   - **After another ACP agent's turns,** that agent writes it: cookie forks
     its conversation, asks the fork with the compaction agent's prompt
     (the body of `compaction.md`), and deletes the fork, so the agent's own
     conversation stays as it was. In the fork, every permission request is
     denied, every question declined, and a `plan` mode set when the agent
     offers one; only its final message counts, within 10 minutes. The
     transcript shows `session summarized for codex by claude`.
   - **After a native model's turns,** or when the outgoing agent cannot
     (its conversation does not hold everything since the latest
     checkpoint, its runtime is away, it cannot fork, or its fork gives no
     usable answer; the transcript says which), the compaction agent writes
     it on the model of the latest native run, from that run's prompt, else
     on its other models and then `utility_model`. The transcript shows
     `session summarized for codex, after build`.
2. **A new ACP session.** The agent starts a new session, even when it had
   one in this session before: it would not know what the other agents
   did. The new session's first prompt carries the summary in a
   `<session_summary>` block of its own, after
   [what the first prompt carries](#what-the-first-prompt-carries) and
   before your message. Its earlier session is closed, not deleted: a
   revert to before the switch resumes it.
3. **No summary, no run.** When nothing can write the summary (the
   outgoing agent cannot, the session used no native model, and
   `utility_model` is not set, say), the run fails with an error saying
   why, and no checkpoint or ACP session is recorded. Its
   message stays in the session, and the agent's next run tries again.

A longer path is a sequence of such switches: A → native → A gives A a new
session from the summary of everything, its own earlier turns included.
Changing the model or the options of one ACP agent is not a switch.

## Forking, reverting, and deleting a session

The agent keeps its own conversation, so cookie keeps it in step when you
change the session's:

- **Fork.** A fork of the session gets its own agent conversation: at its
  first turn cookie asks the agent to fork the source's (`session/fork`),
  and the source keeps its own. An agent without `session/fork` cannot be
  forked after its first reply; the fork is refused with
  `` `<agent>` on `local` can't fork its own conversation ``. A fork at an
  earlier point than the end of the agent's conversation also needs its
  fork to start at a given message (below). An agent whose fork cannot
  start at a given message is asked to fork as you fork the session, so
  the fork holds the conversation as it was then; if the agent cannot, the
  fork is refused.
- **Revert.** After a revert the agent's next turn forks its conversation
  at its last reply the session keeps, then deletes the old conversation.
  The agent must fork at a given message: cookie names it with JetBrains AIR's
  fork point, which Claude Code's and Codex's adapters read. Cookie checks
  whether the agent does once per agent process, after its first reply in
  a run; until then, and for an agent that does not (one without
  `session/fork`, or whose fork ignores the fork point), a revert past the agent's first reply
  is refused with `` `claude` on `local` can't rewind its own conversation ``
  (or that cookie has not checked yet). A revert to before the agent's
  first reply always works: the next turn starts a new agent conversation.
- **Delete.** Deleting a session also deletes the agent's own transcripts
  of it (`session/delete`, when the agent offers it), but never those of
  the session it was forked from.

## Permissions

The agent's harness is the only gate that asks you. Cookie decides what
your rules decide, without asking, and passes the rest of the harness's
questions on to you
([ACP agent permissions](../specs/acp-permissions.md)).

**Calls of cookie's tools.** A call that reaches cookie's
[MCP bridge](#cookies-tools-for-the-agent-the-mcp-bridge) has already passed
the harness's own check. Cookie refuses it when a `deny` rule matches,
giving the agent a denied result that names the rule, and otherwise runs
it. An `ask` rule, or no rule, never stops it: nobody is asked.

**The harness's permission requests.** The agent asks before the calls its
own mode asks about. Cookie matches each request against the document's
rules by its ACP tool kind:

| The agent asks to | Matched as |
|---|---|
| read or search a file | `read`, by the file's path |
| edit, delete, or move a file | `write`, by the file's path |
| run a command | `bash`, by the command |
| fetch a URL | `web_fetch`, by the URL |
| call a tool of an MCP server it connects itself (`mcp__exa__search`) | `mcp`, by `exa_search`, the name cookie gives the same tool |
| call one of cookie's own tools (`mcp__cookie__bash`) | that call's own rules, on the machine it runs on (`bash@labpc`) |
| think | allowed |
| switch its mode, or anything else | asks you |

A `deny` rejects the request and an `allow` (or an earlier grant for the
session tree) allows it, at once. Anything else, an `ask` rule or no rule
at all, is shown to you with the harness's own options, *Always allow*
included, and the one you pick is what the agent gets. A request that
touches several files is allowed only when every file is, and rejected
when any one is denied. So `bash: {"git *": allow}` allows the agent's own
`git` commands as it allows cookie's `bash` tool, and `mcp: {"exa_*":
allow}` covers an `exa` server whether cookie or the agent connects it.

- **One approval per call of cookie's tools.** A request to call one of
  cookie's tools starts that call's row in the transcript, by cookie's name
  for the tool, and the approval is on it with cookie's preview (an edit's
  diff, the command and its machine). Once allowed, the call runs on that
  row without being asked about again.
- **Reject with a note.** The note reaches the agent as a message steered
  into its turn, since an ACP answer carries no text.
- **Always allow is the harness's.** The harness remembers it per tool, not
  per argument: one for cookie's `bash` stops it asking about cookie's
  `bash` on every machine. Only your `deny` rules still apply then.
- **The agent's mode is the session's permission mode.** The TUI's bottom
  bar and the web's mode chip show the agent's mode (`Default`),
  `m` in the TUI cycles it, and the web's mode sheet lists the agent's
  modes. Cookie's own modes (`auto-approve`, `ask`, `yolo`, ...) and the
  approval reviewer do not apply to an ACP session; the tree's mode still
  governs its native-model sessions.
- **No approval expires on its own** unless `[approval] timeout_ms` is set.
  A cron job or a delegated agent that must not wait on you runs the agent
  in a mode that asks less (`acp.mode`), or has `allow` rules for the calls
  it needs.

What the harness asks about depends on the agent and its mode. In its auto
mode, which cookie picks when the agent offers one, it asks about few calls,
and a call it runs without asking never reaches cookie: a cookie `deny` on
`bash` stops the harness's own Bash only when the harness asks. Limits that
must hold there go in the harness's own settings (Claude Code's permission
rules, Codex's sandbox). Cookie's tools always meet your `deny` rules, so
write one for what an ACP agent must never do through them, such as
`machine: deny`, `cron: deny`, `transfer: deny`, or `bash@prod: deny`.

## Questions from the agent

An agent can ask you something mid-turn (ACP elicitation): Claude Code's
`AskUserQuestion` arrives as a form, and an MCP server that needs you to
sign in as a page to open. Cookie advertises both kinds, so the agent asks
instead of guessing or failing. The run waits on you meanwhile, and the
clients show the question in the viewed session:

- **A form** lists its fields in order, each with its title, description,
  and what it takes: a choice (pick one), a multiple choice (pick any), yes
  or no, text, or a number, and whether it is required. **Submit** sends
  your answers; cookie checks them against the form first and names a field
  that does not fit. **Decline** says no, and **Cancel** dismisses the
  question without an answer. With Claude Code, each question comes with an
  *Other* field for an answer of your own; leaving everything empty skips
  the question.
- **A page to open** shows the whole URL and its host, and warns when it is
  not HTTPS, has a punycode host, or carries a user name. Open it yourself
  (cookie never opens or fetches it), finish there, then choose **Done**;
  or **Decline** or **Cancel**. When the agent reports that you finished
  there before you choose, cookie answers Done for you.

No permission rule or mode answers a question: it is the agent asking you,
not an action. Where no one is there to answer, cookie declines it at once
with the reason, so the turn goes on: a session in `auto_approve_n` (a cron
run's default mode), and a headless `cookie run`. Interrupting the turn
cancels a question still waiting. The transcript shows each question as
a row where the agent asked it, `claude asks: “…”`, which says *waiting
for your answer* until it is answered and then how, with the answers given
(`accepted`, then `Plan: safe`). The row splits the turn's work: in the
reduced transcript, what the agent did before the question folds into
its own `Worked for` row, and what it does after opens a new one.

## Cookie's tools for the agent: the MCP bridge

Each ACP session gets one stdio MCP server, `cookie`, whose command is
`cookie runtime mcp-bridge` on the agent's machine. The bridge reaches the
runtime over a local socket, and the runtime relays its messages to the
daemon over the connection it already has. Through it, the agent sees the
tools cookie would offer a model in that session: memory, cron,
`list_agents`, `delegate_subagent` and the subagent tools, MCP servers'
tools, and runtime tools, each listed unless the rules deny it everywhere,
and each call refused when a `deny` rule matches it (see
[Permissions](#permissions)).

The list can change during a session: a machine attached or detached, an
MCP server connecting, a rule changed. The bridge then sends the agent
`notifications/tools/list_changed`, after a call of cookie's tools and at
the start of a turn. Claude Code fetches the new list and can call the new
tools in the same turn. Codex ignores the notification and sees a change
only in a new session.

### Tools on demand

A harness that hides tools behind its own search, such as Claude Code or
Codex, gets every tool from cookie and hides them itself. Set its
declaration to `tool_search = "agent"`. Without the setting, or with
`tool_search = "cookie"`, cookie does the hiding:

- **The bridge lists only the tools a model would be sent up front.** The
  tools of MCP servers and plugins (unless `always_load`), the built-in
  groups that defer, and any group the session sets to `deferred` are left
  out.
- **Two tools stand in for them**, listed when anything is deferred and kept
  once listed: `tool_search`, which gives their definitions as text, and
  `tool_call {name, arguments}`, which runs one. `tool_call` goes through the
  same rules, approvals, and records as a direct call, and the transcript
  shows the tool it ran. A `deny` rule on that tool refuses it.
- **The agent is told what is there** in the context cookie gives it (the
  system prompt, or ahead of its first message): each group, its summary,
  and its tool names. A change is told ahead of the next prompt, never
  mid-turn, and shown in the transcript. A harness that compacts its own
  conversation may drop the list; `tool_search` with an empty query lists it
  again.
- **The tool list stays the same** while groups and servers come and go, so
  the agent's prompt cache holds, and Codex, which ignores
  `tools/list_changed`, can still reach tools that appear mid-session.

Which of cookie's tool groups the agent gets is the document's and the
session's [tool groups](agents.md#tool-groups-and-skills). By default an
ACP agent gets every group but `web`, since a fetch reads the same page
from nearly any machine and the agent has its own; `web: on` brings it
back. Cookie's `read`, `write`, `edit`, and `bash` (`coding`) are offered
for every attached machine, the agent's own included, so that the agent
can work on the machines its own tools cannot reach (see
[Several machines](#several-machines)); `coding: off` leaves the agent its
own tools only. A group that is `deferred` is offered as `on` to an agent
declared `tool_search = "agent"`, whose harness chooses its own deferral,
and hidden behind `tool_search` otherwise. Tool groups only take away: your `deny` rules
still refuse calls. The former `acp.hide_tools` is removed, and a document
that declares it fails.

A result of cookie's tools that holds an image or audio file, such as
`read` of a screenshot, `read_artifact` of an image the user sent, or an
MCP tool's image, reaches the agent as an MCP `image` or `audio` content
block after the text. The bridge's tools return images and audio only to an
agent whose prompts take that kind; to any other, `read` and
`read_artifact` refuse the file and say what to do instead. A PDF or video
file a result still carries goes as an embedded `resource` block with the
file as its `blob`.

## Several machines

The agent's own file and shell tools act on its host machine only.
Cookie's runtime tools reach every machine the session attaches, through
the bridge, as one tool each with a `machine` argument:
`bash` with `machine: "lab"` runs on the lab machine. The argument is
there from the first machine on, so a tool list the agent fetched once
stays true as machines are attached (Codex never fetches it again). Left
out, `machine` is the tool's default, the first machine attached that
offers it, usually the agent's own.

The agent is told this in its first prompt: the session's machines, its
own marked, and that it should prefer its own tools there and use cookie's,
naming the machine, everywhere else. A machine attached or detached
between turns is announced ahead of its next prompt.

The transcript's tools row, pinned under the system prompt in the TUI and
the web client, lists the tools the bridge offers the agent in its latest
turn (*cookie tools · 12 offered to the agent*); the agent's own tools are
not in it.

## In the clients

- **Agent pickers.** The TUI's `/agent` and the web client's agent chip list
  the agents runtimes offer with where the new session (or the viewed
  one) would run them (`claude [on local]`). One that cannot run there is
  shown dimmed with why and cannot be picked: no attached runtime offers it
  (`needs lab attached`), two do (`offered by lab, local: attach one`), or
  its runtime is away or has it disabled (`on lab · unavailable`). No model picker lists
  an ACP agent's synthetic model `acp/<agent>`: the agent chooses its own,
  and the model picker lists the agent's models instead (below).
- **Agent commands.** Once the agent has announced its slash commands, the
  TUI's command palette (`/` on an empty composer, or ctrl+p) lists them
  after cookie's own, marked `(agent)`; a command that takes input asks for
  it. In the web client, typing `/` in the composer lists them above it.
  Choosing one sends `/<name> <input>` to the agent. The agent's skills,
  which Codex announces as commands named `$<skill>`, are listed only for
  a search that starts with `$` (`$review` in the TUI's palette), and
  choosing one sends the mention `$<skill> <input>`, as Codex takes it.
- **Model and effort.** The agent's model option (category `model`) and
  its reasoning effort (category `thought_level`), when it offers them,
  read as the session's model and variant: `claude • Opus[High]` in the
  TUI's title, `Opus • High` on the web client's model chip. The model
  picker (the TUI's `/model` or the title's model, the web client's model
  chip) lists the model option's values, and the variant (the TUI's
  bracketed variant or ctrl+t, the efforts in the web client's model sheet)
  the effort option's, each value with its ID dimmed beside its name: the
  ID an agent document's `models` names it by. Claude Code offers `model`
  and `effort`; Codex `model` and `reasoning_effort`.
- **A new session's draft** offers the options the agent last started a
  session with on the runtime the draft would run it on, with the
  document's `acp.mode`, `acp.config`, and `models` applied: what its new
  session would start with. The daemon remembers them per agent and runtime in
  `acp-agents.json` in its data folder, across restarts. Your choices go
  with the new session and apply when its agent session starts, after the
  document's `acp.config` and `models`; one the agent no longer takes is skipped with a
  note in the transcript. Before the agent has started a session on that
  runtime, a runtime running the shared declaration (`[acp.agents.<id>]`,
  with no `[runtimes.<id>.acp.agents.<id>]` of its own) offers what the
  agent offered on another runtime running it (of several, the list that
  changed last) until the agent starts there; otherwise there is nothing to
  offer yet: send a first message.
- **Attachments.** Files go to the agent as it takes them: images to an
  agent that takes images, audio to one that takes audio, and
  text files, up to 1 MiB, as embedded context to one that takes it
  (Claude Code and Codex do). The composers offer attaching once the
  agent has started on that runtime, or on another runtime as for the
  draft's options, and check files against what it advertised. Each file comes after the label models get,
  `[file Screenshot.jpg attached to this user message · image/jpeg · 671 KB
  · artifact 0c697e90 · included below]`, which names its artifact for
  `read_artifact`, `transfer`, and `<attach artifact=…/>`. Anything else,
  such as a PDF, reaches the agent as that label alone, ended by what the
  bridged tools can do with it: `read_artifact` for text and for images or
  audio the agent takes, else `transfer` when the bridge offers it
  ([file labels](../sessions/media.md#file-labels)).
- **Agent options.** The agent's other options, such as its mode, are the
  session's agent options: `/options` in the TUI, and **All agent options**
  in the web client's model sheet. An on/off option, such as Claude Code's
  fast mode, is a switch in the web client and toggles from its row in
  `/options`. Choosing a value changes it on the agent at once (on a
  draft, when its session starts), and a mode the agent switches to by
  itself (Claude Code leaving plan mode) shows at once too. The session
  keeps its options, model and effort included: when cookie resumes or
  forks the agent's session, after its process stopped while idle
  (`[acp] idle_shutdown_ms`) or the daemon restarted, it sets back every
  value the agent came back without (Codex resumes on its own defaults).
- **Context.** The status line shows how much context the agent's
  conversation uses, as the agent reports it (`ctx` in the TUI, with the
  share of the agent's context window; the tokens in the web client).
- **Usage and cost.** Each turn's usage is what the agent reports when
  its work ends, once for the turn however many steps it took: its input
  counts the cached tokens too (ACP's `inputTokens` leaves them out), and
  its cost is the one the agent reports (Claude Code reports one; Codex
  none). The session's usage and estimated cost add these up, as for any
  other agent.
- **Plan.** The agent's plan shows in the transcript as a checklist after
  the turn's reply, each step done (`[x]`), in progress (`[~]`), or pending
  (`[ ]`), updated in place as the agent works; each turn's plan stays where
  it was.
- **Tool calls** the agent reports name it after their title
  (`Read notes.txt · claude on local`).
- **Tool calls** show what the agent reports as it reports it: the title,
  the kind's icon, and the arguments, updated in place when the agent
  sends them after the call started (Claude Code does); its status; its
  content as text, images, and links; edits as diffs; the files it touched
  as links; and its raw output when it sends no content. With Claude Code,
  the call's tool name (`Read`, `Bash`) is the name it was called by. A
  command the agent runs through a shell string (Codex reports
  `/bin/bash -lc '<command>'`) shows as the command itself. Codex's
  auto-review of one of its calls (its "Guardian Review") shows as one line
  with its verdict and what it reviewed (`Auto-review: approved, low risk`
  · `cat calc.py`), its reasoning as the line's output.
- **Images** the agent puts in its reply show in the reply, as an image a
  model generates does; cookie keeps them with the session.
- **Command output.** A command the agent runs shows its output as cookie's
  own `bash` calls do: in a terminal block that grows while the command
  runs (the agent's ACP terminal, as it streams its output or sends it
  whole), with the exit code once it ends. The output is kept with the
  call, and what does not fit the preview is kept as an artifact. The agent
  runs its commands itself.
- **Notices.** What the agent flags for you (a rate limit, a retry, a
  compaction of its conversation with its summary) shows as a notice in the
  transcript, colored by how much it matters.
- **Steering.** A message you send while the agent works goes into its
  running work: cookie sends it as a prompt during the work, and the agent
  takes it in at its next step. Until the agent takes it, the message waits in
  the pending strip, where any client can take it back; once taken, it
  shows in the transcript where the turn stood, as a steered message does
  for cookie's own agents. With Claude Code and Gemini CLI, cookie waits for
  the foreground tool calls it knows about to end and for its MCP bridge to
  hand off their replies before sending a steer. Background jobs and Stop
  do not wait on this. See [adapter steering policy](../engine/machines.md#steering-while-tools-run)
  for overrides. A message the agent declines keeps waiting and goes with
  its next turn. A scheduled job set to `steer` and a subagent's report
  arrive the same way.
- **Work the agent starts on its own.** An agent can start work with no
  message of yours, such as Claude Code's follow-up when a command it ran
  in the background ends. Cookie shows it as a run of its own, under a row
  saying the agent woke on its own (`<agent>, on its own`), with everything
  it does as in any turn: its reply, its tool calls, its permission requests
  and questions, and cookie's tools. Stop stops that work too; a message you
  send meanwhile goes into it. It shows even after you stopped a run, since
  the agent is already working. A run showing it that fails is not tried
  again: that work goes unshown, and the agent's next work brings a run of
  its own, which waits as a retry would after failed runs.
- **Commands left running.** A command the agent leaves running when its
  call ends (Claude Code's background commands), or when its turn ends or
  is stopped with the call still open (Codex keeps a command running after
  a stop), shows in the session's
  background calls, marked "run by the agent", until it exits. Cookie keeps
  the agent's process and the session alive meanwhile, and an idle daemon
  restart waits for it. Only the agent can stop it: ask it to. If the
  agent lost track of it and will never report its end, **Forget** it (the
  web's Background calls tab, or `s` in the TUI's `/background` panel):
  cookie stops listing it and holding anything for it, without stopping
  it. Cookie does the same on its own when the agent's session that ran the
  command is replaced by a new or forked one. Either way the transcript
  records it as forgotten or no longer followed, not as ended. When the
  command ends, the agent usually starts work on its own to report it, which
  can take up to a minute. For up to 90 seconds after the end, its row in the
  transcript says it is settling, and cookie keeps the process, the session,
  and an idle restart waiting, until the agent follows up or a run starts.
- **The agent's own subagents.** A subagent the agent starts itself (Claude
  Code's Task and Agent subagents) is a session of its own, nested under
  the session that started it, as cookie's own subagents are. Its title is
  the agent's name for it; its runs show what it does, starting with the
  task it got; its permission requests and questions are asked in it. It
  takes no messages: it works on what its parent gives it, and the parent
  agent gets its result. So nothing cookie sends can reach it: anything
  else that arrives for it (a scheduled job's prompt, say) is dropped with
  a note in its session, and `send_message`
  to it fails with `send_message:acp_subagent`, telling its parent agent to
  use its harness's own tools and any other sender to message the parent,
  and a cookie call it makes runs in the foreground, the `background`
  argument refused with a note to use its harness's own background tools. While it works it is in its parent's background
  calls as a `subagent`, beside cookie's own subagents (`delegate_subagent`);
  Stop there or in its own session stops its work. It lives in the agent's
  process: once that process ends, it takes no more turns.
  Its session shows what its agent gives it, never what cookie composes
  for its parent: no system prompt row and no memory row, and its tools
  row lists its parent's cookie tools, since it reaches cookie over its
  parent's bridge. Codex hands the context cookie sent as its parent's
  system prompt on to its subagents, which show it as context from the
  parent; Claude Code gives its subagents a prompt of their own and none of
  that context. An agent cookie does not know is taken to hand its system
  prompt on. A call of cookie's tools the subagent makes shows once, in
  the subagent's session, decided by its rules; one its rules do not offer
  runs in the parent, and shows there. Cookie tells whose call it is by the
  agent's report of it in that session's stream, matched by the call's ID
  when the agent names it in the call's `_meta` (Claude Code names it as
  `claudecode/toolUseId`, Codex as `callId`), else by the tool; a call it
  cannot tell is refused rather than run in another session, such as one
  the agent never reports, or one that does not name its ID while two of
  the agent's sessions are calling the same tool.
- **Questions.** A question from the agent (see [Questions from the
  agent](#questions-from-the-agent)) docks a panel above the TUI's status
  bar, titled `<agent> asks · waiting on you`: Tab moves between the fields
  and the buttons, the arrows between a field's choices, Space picks or
  ticks, Enter picks and moves on or presses the focused button, `c` copies
  a page's link, and Esc cancels. The web client shows it as a card above
  the composer, with the same fields and buttons and an *Open* link for a
  page, and its bottom bar says *waiting for your answer*.
- **Interrupting** a turn cancels it on the agent.
- **Compaction.** `/compact` (in the TUI, the web's compaction action)
  runs the agent's own `compact` command when it offers one (Claude Code
  does), with the focus you give; otherwise it is refused with
  `` `<agent>` does not offer compaction ``. Cookie never compacts an ACP
  agent's conversation on its own; the agent does, and its compaction
  shows as a notice.
- **Titles.** The agent's own title names the session, and each new one
  replaces the last until you rename the session. An agent that names
  nothing gets cookie's generated title after its first reply, on your
  `small_model`; with no `small_model` the session stays untitled.
- **A run that fails because the agent stopped** says why: "the agent
  refused", "the agent hit its output token limit", or "the agent hit its
  turn request limit". What the agent used up to then still counts in the
  session's usage.

## Delegating to an ACP agent

An ACP agent of mode `all` or `subagent` is a delegation target like any
other: name it in a `subagent` rule, and `delegate_subagent` runs a child
session whose turns the agent takes.

```yaml
permissions:
  subagent: { reviewer: allow, codex: allow }
```

The name may be one no agent has yet: an agent of a runtime that dials in is
known only once that runtime connects. The configuration still loads, with a
diagnostic: `cookie config status`, the TUI's `/config`, and the web's
configuration page show

```text
Note: agent `lead` delegates to `codex`, which is not known yet: no agent document has that ID and no connected runtime reports it
```

until the runtime connects and reports the agent; then the note clears and
the agent is a target. Delegating to it before then is refused with
``no agent `codex` (no connected runtime offers it)``. A typo stays a
note.

## Troubleshooting

- **"The agent document's `models` was skipped there".** The agent offers
  none of the entries' models, or not the entry's variant, on that
  runtime: the session runs on the agent's own choice. The model and
  variant pickers show the IDs the agent takes, dimmed beside each name.

- **An authentication error ends the turn.** The run fails with what the
  agent said, typically that authentication is required. Log in to the agent on the
  runtime's machine, as the runtime's user (for a service, the account it
  runs as), and send the message again.
- **The agent is dimmed in the picker, or a session with it is refused
  with "runtime `lab` is not connected".** Its runtime is away. Start
  `cookie runtime serve --daemon ...` on that machine; the agent becomes
  available once it connects.
- **The agent is missing from the picker.** Its runtime has not reported
  it: check the declaration on the runtime's machine (a dial-in runtime) or
  in the daemon's `config.toml` (`local` and templates, applied at the
  daemon's next start), and the daemon's log, which says why it skipped a
  declaration whose ID collides with another agent.
- **"The runtime could not start the agent" (`agent_failed`).** The command
  did not run on the runtime's machine: `npx` or the agent is not on the
  `PATH` the runtime sees (a service starts with a minimal environment; add
  it to the unit or to the declaration's `env`).
- **The run fails with the agent's last stderr lines.** The agent's process
  exited; the next turn starts it again and resumes its ACP session when the
  agent can.
- **"which is not known yet" in the configuration status.** A `subagent`
  rule names an agent no runtime has reported; see
  [Delegating to an ACP agent](#delegating-to-an-acp-agent).
- **A steered message arrives after the turn.** The agent took it with its
  next turn: it declined to take it into its running work, or its work had
  already ended when the message reached it.
- **"speaks ACP v3; cookie needs ACP v2 or v1".** The agent answered
  `initialize` with a version cookie does not speak. Use a version of its
  adapter that speaks v2 or v1.
- **"can't rewind its own conversation" or "can't fork its own
  conversation".** The agent cannot fork its conversation where the
  revert or the fork would cut it (see
  [Forking, reverting, and deleting a session](#forking-reverting-and-deleting-a-session)).
  Revert or fork to before the agent's first reply, or go on from where
  the session is. "cookie has not yet checked" clears after the agent's
  next reply.
- **The agent's question was declined without you seeing it.** The session
  runs unattended: its permission mode is `auto_approve_n` (a cron run's
  default), or it is a headless `cookie run`. The transcript's info line
  says so; switch the mode to answer questions yourself.
- **The agent does not see cookie's tools.** `cookie runtime mcp-bridge`
  must run on the runtime's machine; the session says when the bridge could
  not be opened.
