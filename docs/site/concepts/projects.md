# Projects

A *project* is a named body of work the daemon keeps, such as a repository
you come back to across machines. A session may belong to one project, and
moves in or out of one at any time. A project carries:

- a **name** and an optional **emoji** clients show before it;
- **defaults** for a new session: the runtimes it attaches, the agent it
  starts with, and its [tool groups and skills](../sessions/index.md#tool-groups-and-skills),
  which a new session copies;
- its own **`AGENTS.md`**, instructions every session of the project gets;
- its **memories**, `project://<name>/…`, with an **overview** shown in full
  to its sessions.

## Sessions in a project

A session belongs to no project unless one is chosen when it is created or
later. A new session in a project attaches the project's default runtimes
when it names none, and starts with the project's agent. A session moves to
another project, or out of any, at any time, also while it runs: the move
takes effect at its next run, and never changes the session's attachments or
agent. A subagent belongs to its root session's project and moves with it.

Root sessions in a project get its `AGENTS.md` (after yours, before the
workspace's; see [AGENTS.md context](../extend/agents.md#agentsmd-context))
and a `## Project <name>` section in their
[memory snapshot](../sessions/memory.md#what-the-model-sees): the overview in
full, then an index of the project's other memories. Subagents see neither.

## Memory

A project's memories live in `~/.cookie-agent/memory/projects/<name>/`; the
folder's name is the project's name. The daemon creates
`project://<name>/overview` empty with the project, and owns its
description. A memory can be written only to a project that exists, by an
agent or by you: projects are created from a client, never by writing memory.

## In the clients

The web client groups its sessions sidebar by project
([web guide](../clients/web.md#sessions-and-chat)), the TUI shows the
session's project in its bottom bar and `/project` moves it
([TUI guide](../clients/tui.md#projects)), and the CLI has `cookie project`
and `cookie --project <name>`.

## Managing projects

Any client creates, edits, and deletes projects, and `cookie project` does
from the command line. Every change sends the revision it read, so two
clients never overwrite each other.

- **Rename** moves the memory folder with the project. Old
  `project://<old>/…` URLs in transcripts no longer resolve; sessions keep
  the project, and their next run shows the new name.
- **Delete** removes the project's sessions, its whole memory folder, its
  `AGENTS.md`, and its defaults. It is refused while a session of the project
  runs.

The project itself lives in `~/.cookie-agent/projects/<id>/`: `project.toml`
(name, emoji, defaults) and the optional `AGENTS.md`. See
[`cookie project`](../clients/cli.md#cookie-project)
and [Projects](../reference/protocol.md#projects) in the protocol reference.
