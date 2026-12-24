# Permissions

Every tool call a model makes passes a permission check before it runs. The
check asks one question: may this *action* touch this *resource*? The answer
comes from rules, and an `ask` answer comes from you, or from a classifier on
your behalf, depending on the session's *mode*.

## Actions and resources

Each tool declares a permission *action* and names the *resource* of each call:

| Action | Tools | Resource |
|---|---|---|
| `read`, `write` | file tools (`write` also covers `edit`) | the file path |
| `bash` | `bash` | the whole command string |
| `web_fetch` | `web_fetch` | the URL |
| `mcp` | MCP tools | the tool's name |
| `subagent` | `delegate_subagent` | the subagent's agent ID |
| `message` | `send_message` | the recipient's relation: `parent`, `child`, `sibling`, `*` for another session of the tree, `other_tree` |
| `memory`, `memory_write` | memory tools | the memory URL |
| `cron`, `webhook` | cron and webhook tools | the target kind: `root`, `subagent`, or `new` |
| `machine` | `attach_machine`, `detach_machine` | the workspace, on the target runtime (`machine@labpc`) |
| `asset` | [asset tools](../sessions/assets.md) | what the call does: `read`, `write`, `delete` |
| `share` | `share_link` | what it shares: `asset` or `forward` |
| `forward` | [forward tools](../sessions/forwards.md) | what the call does: `write`, `read`, `delete` |

Actions are free-form labels, so a runtime's or a plugin's tools can declare
actions of their own. A few tools declare none and are always allowed, such
as `read_artifact`, which reads only the tree's own retained output; a
family's listing tool is offered whenever another tool of its family is. See
[Resource labels](../extend/agents.md#resource-labels).

## Rules

An agent document maps each action to an effect, `allow`, `ask`, or `deny`,
either outright or per resource pattern:

```yaml
permissions:
  read: allow
  bash:
    "git status": allow
    "*": ask
  write:
    ".env*": deny
    "*": ask
```

The most specific pattern wins, and whatever no rule matches asks: a
resource your key's patterns leave out, and every action you name no key
for, plugins' and runtimes' own included. Only a `deny` you write denies. A
tool is offered unless a `"*": deny` covers its action with no `allow` or
`ask` beside it; an MCP tool is offered unless a `deny` matches its name. So
`mcp: {"my_chrome_*": ask}` alone still offers every server's tools, each
asking; add `"*": deny` to limit an agent to one server. See
[Permissions](../extend/agents.md#permissions).

## Defaults

The daemon supplies a default for most actions, which applies only while the
document names no key for that action (a key with a runtime selector
counts); a declared key replaces the default entirely. "None" means no
default rule, so each call asks. Internal agents, which call no tools, are
denied every action. `/permissions` shows a default with the source
`default`.

| Action | Root run | Delegated run |
|---|---|---|
| `read`, `web_fetch` | `allow` | `allow` |
| `write` | `"${workspace_dir}/*": allow`, `"*": ask` | the same |
| `bash` | none | none |
| `mcp` | `"*": ask` | `"*": ask` |
| `subagent` | `deny`: an agent delegates only to the subagents its document names | `deny` |
| `message` | follows its `subagent` rules: `allow` when one allows, `ask` when one asks, else `deny` | `*`: `allow`; `other_tree`: `ask` |
| `memory` | `allow` | `"agent://${agent_id}": allow` |
| `memory_write` | `user://*`, `agent://${agent_id}`, `machine://${session_machine}/*`, `project://${session_project}/*`: `allow` | `"agent://${agent_id}": allow` |
| `cron`, `machine` | `allow` | none |
| `asset` | `allow` | `deny` |
| `share` | `ask` | `deny` |
| `webhook` | `ask` | none |
| `forward` | `read: allow`, `"*": ask` | `deny` |

Whatever the rules say, a cron job or webhook an agent creates targets only
its own session or one below it, and a run attaches machines to its own
session only. See [Memory permissions](../extend/agents.md#memory-permissions),
[Cron permissions](../extend/agents.md#cron-permissions), and
[Webhook permissions](../extend/agents.md#webhook-permissions).

## How the levels combine

A run's rules come from three levels: the daemon's defaults, the agent
document, and the session's own rules, which you add in `/permissions`, the
web client's permissions panel, or with `cookie run --allowed-tools` without
touching the agent. They merge into **one rule list**:

1. the defaults, for each action the document names no key for;
2. the document's rules;
3. the session's rules. A session rule with the same action, runtime selector,
   and pattern as a rule above replaces it; any other session rule is added.

That one list decides everything: a tool is offered unless a `"*"` deny
covers its action with no rule that allows or asks, and a call follows the
most specific matching rule, with a session rule winning a tie, or asks when
none matches. `/permissions` shows the same list, each
rule with its source (`session`, `agent`, or `default`).

| Session rule | Document and defaults | A call |
|---|---|---|
| `cron: deny` | default `cron: allow` | none: the cron tools are hidden |
| `memory: {"user://*": deny}` | default `memory: allow` | `user://` denied, every other memory readable |
| `bash: {"cargo test *": allow}` | `bash: {"*": ask}` | `cargo test` runs, the rest asks |
| `bash: {"*": allow}` | `bash: {"*": ask, "git push *": deny}` | `git push` denied, the rest runs |
| `bash: {"git push *": allow}` | `bash: {"*": ask, "git push *": deny}` | `git push` runs, the rest asks |
| `mcp: deny` | default `mcp: {"*": ask}` | none: the MCP tools are hidden |

So a session can turn off a tool a default gives (memory, cron, MCP,
attaching), and a broad session rule does not override a narrower rule
of the document: to change that rule for one session, override that exact
pattern, which is what editing a row in `/permissions` does. See
[Session permission overlays](../extend/agents.md#session-permission-overlays).

## Rules for one runtime

A rule keyed `action@runtime_id` applies only to that runtime's tools,
whatever workspace they work in, so `bash: ask` with `bash@labpc: {"git *":
allow}` lets git run freely on `labpc` and asks for everything else. Of the
daemon's own tools' actions, `message` takes no selector;
`subagent@labpc` checks a root's delegation that gives its subagent the
`labpc` runtime (see [Delegating to runtimes](../sessions/delegation.md#limiting-where-the-root-delegates)).
See [Runtime selectors](../extend/agents.md#runtime-selectors).

A path pattern starting with `~/` means the home directory of the runtime the
tool runs on, so `read: {"~/notes/*": allow}` allows the notes under each
runtime's own home. On a runtime that does not report its home the pattern
matches nothing. See
[Paths under the home directory](../extend/agents.md#paths-under-the-home-directory).

## Modes and approvals

A rule that says `ask` is resolved by the session tree's *permission mode*,
shown in the TUI's bottom bar and shared by every client:

| Mode | An ask is |
|---|---|
| `auto-approve` | decided by the `approval` reviewer agent, which passes to you what it will not approve |
| `auto-approve-n` | decided by the reviewer; what it would pass to you is rejected |
| `auto-approve-y` (the default) | decided by the reviewer; what it would pass to you is approved once, unless its review failed |
| `ask` | always yours |
| `yolo` | approved at once |

The reviewer judges each call against the whole session: your messages, in
order, with what the agent has done so far (its tool calls and their
outcomes, never their output) and the project's `AGENTS.md`. Only your own
messages, your scheduled prompts, and `AGENTS.md` authorise a call; a later
aside adds to the task rather than replacing it. Each decision comes with a
one-sentence reason, shown to you and, on a denial, to the agent. A review
that fails is passed to you in `auto-approve` and `auto-approve-y` and
rejected in `auto-approve-n`. The mode is kept with the tree's settings, so it
survives a daemon restart. See
[The approval reviewer](../extend/agents.md#the-approval-reviewer).

A `deny` rule and the doom-loop guard hold in every mode.

An approval shows the call as it will run, such as the command or the diff
of an edit, and you allow it once, allow it for the whole session tree,
reject it, or reject it with a note for the agent. See
[Live permission modes](../extend/agents.md#live-permission-modes) and
[Approvals](../clients/tui.md#approvals).

An [ACP agent](../extend/acp-agents.md#permissions)'s session uses no
mode and no reviewer: its harness asks you in its own way. Cookie refuses a
call of its tools that a `deny` rule matches and runs the rest, and answers
the harness's own permission requests with your `deny` and `allow` rules.

## What permissions do not do

Rules decide which calls run; they are not a sandbox. An allowed `bash`
command runs with your user's rights, and `cat .env` is a `bash` call, not a
`read`. See [Security](../daemon/security.md).

## Not a permission: tool groups and skills

Which tool groups a session is offered, and which skills it loads, are not
permissions: a session, its agent document, and its project choose them
(see [Tool groups and skills](../extend/agents.md#tool-groups-and-skills)).
They only take tools away; the rules above still decide every call of a
tool that is offered. Skills take no permission at all.
