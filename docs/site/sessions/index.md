# Sessions

A session is one conversation with an agent, saved as it goes; delegated
sessions form a tree under the root that started them (see
[Sessions](../concepts/sessions.md)). This page covers opening, titling,
reverting, forking, and deleting sessions; the rest of this section covers
files, sharing, compaction, goals, held sessions, usage, scheduling,
webhooks, memory, and forwards.

Use `/sessions` to search and open saved sessions, or `/new` for a fresh root.
Selecting a saved session restores its visible transcript; submitting another
message continues it. A headless continuation uses:

```sh
cookie run --resume-session <session-id> "Continue the investigation"
```

See [Command line](../clients/cli.md#headless-runs) for selection overrides. For shortening model
context without removing the saved log, see [Compaction](compaction.md).

The session lists show the sessions active in the last 30 days in the TUI,
and in the web client the last 7 days, or as far back as its filter says.
Both also show every pinned, unread, or busy session (a run going, an
approval or a question waiting, a background call running, a subagent that
can still wake it, or a cron job that will) whatever its age. In the TUI,
**Older** (Ctrl+O in `/sessions`) adds a month at a time; the web client's
filter picks a longer date, and with nothing in its default 7 days it
lists the 7 days up to the newest session.

## Titles

Root sessions may generate a title from their opening user messages according to
the [Session Title](../engine/sessions.md#session_title) configuration. A delegated session is titled immediately
from the `delegate_subagent` description instead. The description is bounded by
`session_title.max_chars`, and the delegated child does not run the title
internal agent. A session a cron job or webhook starts is titled at once,
from its owner's title or name and the thread key or time, unless its
template asks for the automatic title (`title_auto`):
see [webhooks](webhooks.md#session-titles) and
[scheduling](scheduling.md#session-titles).

## Revert

Revert is available only while the session is idle. It removes every event
after the selected positive sequence from `events.jsonl`; new events reuse the
freed sequence numbers. A run left holding nothing but its start goes with it,
and a run the cut falls inside is closed as interrupted, along with its open
tool calls, internal agents, and approvals. Subagent sessions created by the
removed delegations are deleted, together with their own subagents; a revert
that would delete a running subagent is refused. A revert cannot be undone:
fork first to keep the current branch.

The clients revert, and fork, at these points:

- **A user message.** The cut falls just before the message: the run it
  started goes, so the session ends with the reply before it, and the
  message's text goes back into the composer for editing. A fork here is
  an edit in a fork: the new session ends before the message, and the
  message's text waits in its composer.
- **The end of a reply.** The cut keeps the reply and drops what came
  after it: the next run, or a producer's message, a goal, or a compaction
  that started before the next run. Settings changed after the reply, such
  as the permission mode, the session's rules, or the tool groups, stay; the
  model, and the agent with it, go back to the ones the last kept run ran
  on. The last reply has nothing after it to revert; a fork there copies the
  whole session.
- **A text the agent wrote inside a finished run** (web client only),
  before its reply, such as between tool calls. The cut keeps the text
  and the rest of the model turn that wrote it, and drops what came
  after; the run ends there as interrupted, and so do the tool calls that
  turn asked for.
- **A compaction.** The revert drops the compaction, cutting where the
  input it summarized ended, so the model reads the full conversation
  again. A compaction inside a run cuts into the run, which closes as
  interrupted.

Both clients offer Revert and Fork on messages and replies, and Revert on
compaction rows; see the [TUI](../clients/tui.md) and the
[web client](../clients/web.md#copy-revert-and-fork).

## Fork

Fork copies a saved session up to a point into a new, independent session,
cutting where a revert to the same point would (see [Revert](#revert)); the
source may be running. The fork keeps the history as it was, takes the
source's settings as they are when it forks (its model as a revert to the
same point would set it), and links the stored files into its own tree
without copying their bytes, so deleting the source loses none of them.

A fork does not take its source's subagents. The conversation comes along,
including what the subagents reported, but the subagents stay the source's:
the fork starts with no children, `read_subagent_result` refuses the source's,
and the fork creates its own when it delegates. Each delegation record the fork leaves
behind is replaced by a `record_omitted` event (see
[Events](../reference/events.md#delegation)).

A fork of a root session is a new root, with a tree of its own, and may be taken
from a session another process owns. A fork of a delegated session stays inside
its source's tree, so it is published into that root's directory and needs that
tree's ownership: forking a subagent of a tree another process holds fails with
`session_owned_elsewhere` ("This session is open in another cookie process.").

In the TUI and the web client, choose **Fork** from a user message or from
the end of a reply. The new title receives ` (fork)`, and the new session is
selected; a fork from a user message has that message's text in its
composer.
## Delete

Deleting a session removes its whole tree from disk: the root session, every
subagent session under it, their `events.jsonl` and `metadata`, and the
tree's artifacts (uploads and retained tool output). Only a root can be
deleted; a subagent goes with its root. Its background calls are stopped
without reporting. A delete cannot be undone: fork first to keep a copy.

The daemon refuses while any session of the tree is running or compacting,
while another cookie process owns the tree, and when the root gained events
since the client showed it, such as another client's new turn. Every client
is told the sessions are gone.

In the TUI, open `/sessions`, highlight the session, press Ctrl+D (or Delete
while the list has focus), and confirm with `y`. In the web client, choose
**Delete…** in the session row's ⋮ menu (or right-click the row) and confirm. See
[`session.delete`](../reference/protocol.md#delete).

## Tool groups and skills

A session chooses which tool groups it is offered and which skills it
loads, one at a time (see
[Tool groups and skills](../extend/agents.md#tool-groups-and-skills) for
groups, states, and layers):

- **A tool group** is `on` (sent up front), `deferred` (found with
  `tool_search` when needed: loaded where the model can, run with
  `tool_call` elsewhere), or `off` (not offered). A choice names the group exactly, on its runtime: `coding@labpc`,
  `mcp:playwright@local`, `mcp:exa` for a top-level MCP server, `memory` for
  a daemon group.
- **A skill** is on or off for the agent. One that is off is left out of
  the skill listing and refused by the `skill` tool; you can still run it.
- **Any choice of the session beats the agent document's rules,** however
  general they are. Picking the state the layers below give removes the
  choice; **Reset** does too.
- **When it applies.** From the session's next request. A deferred tool
  that goes off leaves at once; a tool that was sent up front stays listed
  to the model until the context is next refreshed, and a call to it is
  refused. A group turned on joins as any new tool does.
- **Projects.** A project's defaults choose groups and skills the same way;
  a new session in the project starts with a copy of them, so they beat
  the agent document too. Editing the project later changes no existing
  session, and moving a session keeps its choices.
- **History.** The choices are a setting of the session: they survive a
  restart, a revert to a reply's end keeps a change made after it, and a
  fork copies them. Subagents start from their own agent document.

## Messages between agents

In the TUI and the web client, mail from a session's parent shows in the
session's transcript as a message bubble under a label that says where it
came from: *from parent agent `explore_1a2b3c4d`*. The bubble shows what the
message says, without its `<agent_message>` tags; the hint on how to reply
that closes it, as the model reads it, folds under **How to reply**. The
task the parent delegated the session with is its first such message and
shows the same way. Clicking the label (in the TUI, its `↗ open`) opens the
parent's session. An ACP agent's own subagent shows its task, and any later
message from its parent, the same way.

Every other message between agents is a block of its own, which never folds
into a worked-for row and splits it instead: *Message from subagent …*,
*from sibling agent …* (another child of the same parent), *from agent …*
(any other session of the tree), or *from another session `<uuid>`* (a
session of another tree) for one the session got, and *Message to …* for a
`send_message` call the session made, an ACP agent's through cookie's tools
included. Its header shows the message's first line, and opening it shows
the whole message, without its `<agent_message>` tags or reply hint; on the
web, its arrow opens the sender's session, or the recipient's. A subagent's
report, of a turn it finished or of a background delegation that ended, is
such a block too: *Message from subagent `explore_1a2b3c4d`*, with how its
turn ended when it did not complete (*(failed)*), showing the report
without its `<subagent_report>` tags or the note for the model that closes
it. Limits on mail are in [`[messaging]`](../engine/agents.md#messaging).

## Where sessions are stored

Every session lives in one store, `~/.cookie-agent/sessions/`, whatever
directory the daemon was started in; each session records its own working
directory, and projects group sessions. A root session's folder is
`sessions/<yyyy-mm>/<session-id>/`, named for the month (UTC) its id was
created in, and never moves; its subagents live under its `subagents/`
folder. `sessions/layout.json` records the store's layout version and
history format.

A daemon that finds a store laid out by an older build, with a folder per
directory, moves every session into its month once, before it accepts
connections. A session that cannot move, such as one another cookie process
holds, stays in its old folder: the daemon's log and the configuration
diagnostics (`/config` in the TUI, Settings in the web client) name it, it
is not listed, and every start tries again. A daemon refuses a store a
newer build laid out and names the build it needs.

One process writes a tree at a time; another cookie process can read it as
a read-only snapshot (see [Ownership](../concepts/sessions.md#ownership)).

## Lifecycle and persistence

A new empty session exists only in memory: its folder is created when the
first message is submitted, so closing an empty session leaves nothing.
History is an append-only log, `events.jsonl`; the `metadata` file beside
it is a cache, rebuilt from the log when it is missing or stale. The
session's own settings (its model pick, permission rules and mode, tool
groups, and approvals for the tree) are in `settings.json` beside it,
written when they change; it is not a cache, and a damaged one stops the
session from loading. The agent, its models, and the rest of the shared
setup are not copied into the session: each run reads them as they are
then, so an edited agent reaches existing sessions at their next run. A build
reads what a newer build wrote tolerantly, skipping what it does not know
([Reading a log](../reference/events.md#reading-a-log)).

Streamed text, reasoning, and tool progress are live-only: reattaching
while a reply streams shows the finished turns, then the reply from the
next live output on, and a daemon that dies mid-reply leaves no partial
reply. A crash loses at most the bookkeeping written since the last sync,
and the log always reopens cleanly. A clean shutdown cancels the runs in
flight; after a crash, reopening a session settles its interrupted work,
subagents included, before it is usable. See [Held sessions](held.md).

## History formats

A session log records its history format. A newer cookie converts older
sessions as it starts, before it accepts connections, keeping each original
log beside the new one as `events.jsonl.v<N>.bak`; a session another cookie
process holds then is converted when this one first takes it for writing.
A build cannot open a session a newer build wrote, and asks for a newer
cookie. History format 9 rewrites no log: a format-7 or format-8 session
gets its `settings.json`, from the settings its log recorded, when it is
first opened for writing, and its log is marked as format 9 from there on;
until then it lists without its settings. Older formats convert to format 8
first.

**Before upgrading, stop every older process that can write the store**,
including daemons and `cookie sessions upgrade` commands on other hosts that
share the data directory, and back up the session folders. Do not point an
older build back at a converted store; to roll back, restore the backup into
a separate data directory. To convert every session without starting a
daemon:

```sh
cookie sessions upgrade
```

It moves the store to this build's layout first, as a daemon's start does,
then converts every session. It reports each tree it converted, each it
skipped because another cookie process holds it, and each session it cannot
convert, and exits nonzero when there was one. If any log in a tree needs
a newer cookie, the command reports that and leaves the tree alone. The
backups stay until you delete them. See
[History formats](../reference/events.md#history-formats).
