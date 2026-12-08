# Permissions

Every tool call a model makes passes a permission check before it runs. The
check asks one question: may this *action* touch this *resource*? The answer
comes from rules, and an `ask` answer comes from you, or from a classifier on
your behalf, depending on the session's *mode*.

## Actions and resources

Each tool declares a permission *action* and names the *resource* of each call:

- `read` and `write` (`write` also covers `edit`): the file path;
- `bash`: the whole command string;
- `web_fetch`: the URL;
- `subagent` (`delegate_subagent`): the subagent's agent ID
  (`read_subagent_result` takes no permission: it reads only sessions of
  the caller's own tree); `message`: the recipient's relation,
  `parent`, `child`, `sibling`, `*` for another session of the same tree, or
  `other_tree` for a session in another tree;
- `mcp`: the MCP tool's name;
- `memory` and `memory_write`: the memory URL;
- `cron`: the target kind of the cron job a call touches, `session`,
  `subagent`, or `new`;
- `machine` (`attach_machine`, `detach_machine`): the workspace, checked on
  the target runtime (`machine@labpc`);
- `asset` (the [asset tools](../sessions/assets.md)): what the call does,
  `read`, `write`, or `delete`;
- `share` (`share_link`, [share links](../sessions/sharing.md)): `asset`;
- `webhook` (the webhook tools, [webhooks](../sessions/webhooks.md)): the
  target kind of the webhook a call touches, `session`, `subagent`, or
  `new`.

Actions are free-form labels, a lowercase letter then up to 31 lowercase
letters, digits, or underscores, so a runtime's or a plugin's tools can
declare actions of their own. A few tools declare none and are always
allowed, such as `read_artifact`, which reads only the tree's own retained
output. A family's listing tool (`cron_list`, `webhook_list`, `forward_list`,
`asset_list`) declares none either: it is offered whenever another tool of
its family is, and never asks. `list_runtimes` is offered whenever
`attach_machine` or `delegate_subagent` is, so when a `machine` or `subagent`
rule allows or asks, and never asks. See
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
for, plugins' and runtimes' own included. Only a `deny` you write denies, and
a tool is not even offered when a `"*": deny` covers its action with no
`allow` or `ask` beside it. See [Permissions](../extend/agents.md#permissions).

Most actions have a default by the agent's mode, which applies only while
the document names no key for that action (a key with a runtime selector
counts). Every agent that is not internal gets:

| Action | Default |
|---|---|
| `read` | `allow` |
| `write` (and `edit`) | `"${workspace_dir}/*": allow`, `"*": ask`: edits in the workspace, asking for any other path |
| `web_fetch` | `allow` |
| `mcp` | `"*": ask` |
| `subagent` | `deny`: an agent delegates only to the subagents its document names |
| `message` | `*` (its own tree): for a delegated run `allow`, for a root run as its `subagent` rules, `allow` when one allows, `ask` when one asks, else `deny`; `other_tree` (another tree): for a delegated run `ask`, for a root run as its `subagent` rules |

`bash` has no default: each command asks. Internal agents, which call no
tools, are denied every action. So every agent that is not internal is
offered the connected MCP servers' tools and asks before each call. A declared key replaces its action's
default entirely: `mcp: {"my_chrome_*": ask}` offers only that server's
tools, and `mcp: deny` hides them all. `/permissions` shows a default with
the source `default`. See [MCP default](../extend/agents.md#mcp-default).

The memory actions have a default by whether the run is delegated, with the
same rule that a declared key replaces it (patterns may use `${agent_id}`,
`${session_machine}`, and `${session_project}`):

| Run | `memory` | `memory_write` |
|---|---|---|
| root, agent not internal | `allow` | `user://*`, `agent://${agent_id}`, `machine://${session_machine}/*`, `project://${session_project}/*`: `allow` |
| delegated, agent not internal | `"agent://${agent_id}": allow` | `"agent://${agent_id}": allow` |
| internal agent | none | none |

So a root agent reads every memory and writes the memory related to its
session, and `memory: deny` turns memory off. See
[Memory permissions](../extend/agents.md#memory-permissions).

The `cron` action, which the [cron tools](../sessions/scheduling.md#agents-and-the-cron-tools)
use, has a default the same way: `cron: allow` for a root run of any agent
but an internal one, and none for a delegated run or an internal agent, so a
subagent sees the cron tools only when its document grants `cron`. Whatever
the rules say, an agent can target only its own session or one below it, and
only you, from a client, can set a new-session job's permission mode or pin
its model. See [Cron permissions](../extend/agents.md#cron-permissions).

The `machine` action defaults the same way: `machine: allow` for a root run
of any agent but an internal one, and none for a delegated run, so a subagent
attaches machines only when its document grants `machine`. A run attaches to
its own session only. See
[Attaching from a session](runtimes.md#attaching-from-a-session).

The `asset` action has a default by whether the run is delegated too:
`asset: allow` for a root run of any agent but an internal one, and
`asset: deny` for a delegated run at any depth, so a subagent sees the
asset tools only when its document grants them. Assets have no owner: a
rule applies the same to every asset a session can see. See
[Assets and figures](../sessions/assets.md#permissions).

The `share` action (`share_link`, whose resource is `asset`) defaults to
`share: ask` for a root run of any agent but an internal one, and
`share: deny` for a delegated run at any depth: a link publishes an asset,
so no default allows it. See [Share links](../sessions/sharing.md).

The `webhook` action (`webhook_create`, `webhook_update`, and
`webhook_delete`, with `webhook_list` offered beside them) defaults to `webhook: ask` for a root run of any agent
but an internal one, and to none for a delegated run, which then does not
see the tools: a webhook opens a public URL. A webhook's thread prompt is
sent into its new sessions as a plain user message, so `webhook: allow`
lets an agent write messages that read as yours without asking. See
[Webhooks](../sessions/webhooks.md) and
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
| `auto-approve` (the default) | decided by the `approval` reviewer agent, which passes to you what it will not approve |
| `auto-approve-n` | decided by the reviewer; what it would pass to you is rejected |
| `auto-approve-y` | decided by the reviewer; what it would pass to you is approved once, unless its review failed |
| `ask` | always yours |
| `yolo` | approved at once |

The reviewer judges each call against the whole session: your messages, in
order, with what the agent has done so far (its tool calls and their
outcomes, never their output) and the project's `AGENTS.md`. Only your own
messages, your scheduled prompts, and `AGENTS.md` authorise a call; a later
aside adds to the task rather than replacing it. Each decision comes with a
one-sentence reason, shown to you and, on a denial, to the agent. A review
that fails is passed to you in `auto-approve` and `auto-approve-y` and
rejected in `auto-approve-n`. The mode is kept in the tree's log, so it
survives a daemon restart. See
[The approval reviewer](../extend/agents.md#the-approval-reviewer).

A `deny` rule and the doom-loop guard hold in every mode.

An [ACP agent](../extend/acp-agents.md#permissions)'s session uses no
mode and no reviewer: its harness asks you in its own way, and the agent's
own mode stands in for the permission mode. Cookie refuses a call of its
tools that a `deny` rule matches and runs the rest, and answers the
harness's own permission requests with your `deny` and `allow` rules,
showing you what they leave open. An approval shows the call as it will run, such as the command or
the diff of an edit, and you allow it once, allow it for the whole session
tree, reject it, or reject it with a note for the agent. See
[Live permission modes](../extend/agents.md#live-permission-modes) and
[Approvals](../clients/tui.md#approvals).

## What permissions do not do

Rules decide which calls run; they are not a sandbox. An allowed `bash`
command runs with your user's rights, and `cat .env` is a `bash` call, not a
`read`. See [Security](../daemon/security.md).

## Not a permission: tool groups and skills

Which tool groups a session is offered, and which skills it loads, are not
permissions: a session, its agent document, and its project choose them
(see [Tool groups and skills](../extend/agents.md#tool-groups-and-skills)).
They only take tools away; the rules above still decide every call of a
tool that is offered. Skills take no permission at all: the `skill` action
is gone, and a document that names it fails.
