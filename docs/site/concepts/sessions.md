# Sessions

A *session* is one conversation: its messages, the runs that answered them,
every tool call with its result, and the settings it ran with. The daemon
keeps each session as an append-only event log, and every client renders the
session from those events.

## Trees and delegation

A session you start is a *root*. When its agent delegates a task with
`delegate_subagent`, the daemon creates a child session for the subagent,
under the root; the subagent may delegate in turn, up to the configured depth.
Together they form a *session tree*. Each subagent has a short handle, such as
`explore_1a2b3c4d`, by which the agents address it: to read its result, send
it a message, or stop its turn. A subagent reports every turn it finishes to
its parent, and runs on whether or not the parent waits. See
[Delegation](../engine/agents.md#delegation), [Agent messaging](../engine/agents.md#messaging),
and the [delegation tools](../reference/tools.md#delegation-and-skills).

Usage, permission modes, and approvals granted "for the session tree" all apply
to the whole tree; `/usage` shows the selected session and its tree.

## Where sessions live

Every session lives in one store under `~/.cookie-agent/sessions/`, each tree
in its own folder with its subagents below it and the artifacts its tools
retained. A session exists on disk from its first message. Each records the
directory it works in, which decides where it is listed: the TUI shows the
sessions of the directory it was started in, and Ctrl+A in its session picker
switches to every directory's; the web page lists every directory's. See
[Where sessions are stored](../sessions/index.md#where-sessions-are-stored).

A session's directory is its first workspace, as the runtime reported it, so
`~/web` typed in the browser and `/home/ada/web` sent by the TUI are one
directory, listed together. Subagents share their parent's directory. See
[Instances and workspaces](../runtimes/index.md#instances-and-workspaces).

## Ownership

One process writes a tree at a time. The daemon that opens a tree takes its
`owner.lock`; another cookie process, such as a standalone TUI beside a
running daemon, can read the tree but shows it as a read-only snapshot until
the owner exits. Clients of one daemon share its ownership, so they all write.

## History that lasts

The log is a compatibility surface: a later build reads it, and a build that
changes its format converts older logs when it opens them. See
[History formats](../sessions/index.md#history-formats).

## Changing history

[Revert](../sessions/index.md#revert) removes a message and everything after
it; [fork](../sessions/index.md#fork) copies a session up to a message;
[compaction](../sessions/compaction.md) replaces older context with a summary;
[delete](../sessions/index.md#delete) removes a whole tree from disk.

## What a session is bound to

A session has one selection (agent, model, variant, preset) shared by every
client, one permission mode for its tree, and the runtimes it attaches. A run
freezes its model binding and system prompt when it starts, so changes to the
configuration apply from the next run. See [Agents and presets](agents.md) and
[Runtimes](runtimes.md).
