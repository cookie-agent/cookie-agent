# Memory

Memory is what agents keep between sessions: notes about you, about each
agent's work, about each machine, and about each project. The daemon stores
memories as Markdown files with a short frontmatter, and agents read and write
them with tools, so what one session learns the next can use.

## Layers

| Layer | URL | For |
|---|---|---|
| `user` | `user://<category>` | you: preferences, conventions, how you like to work |
| `agent` | `agent://<agent>` | one agent's own notes about doing its job |
| `machine` | `machine://<machine>/<name>` | one [machine](machines.md): toolchains, paths, services |
| `project` | `project://<project>/<name>` | one [project](projects.md), wherever its checkouts live |

Every agent has its own `agent://` memory from the start, and every project
an `overview`. See [Layers and files](../sessions/memory.md#layers-and-files).

## How agents use it

Memory comes with the `global` runtime, which new sessions attach. A run
starts with a snapshot of it: every `user` memory, the agent's own, an index
of the memories of the session's machines, and, in a project, the project's
overview. The memory tools search, read, and change memories by URL, and the
system prompt asks the agent to keep the memory related to its session small,
accurate, and current. See
[What the model sees](../sessions/memory.md#what-the-model-sees).

The `memory` and `memory_write` permission actions govern the tools; see
[Permissions](permissions.md#defaults).

## Where it lives

Memories are files under `~/.cookie-agent/memory/` on the daemon's machine,
one folder per layer, so you can read, edit, or version them like any other
files. `/memory` in the TUI and the web page, and `cookie memory`, list, edit,
create, and delete them through the daemon, and show files that are not valid
memories with the reason. See
[Managing memory](../sessions/memory.md#managing-memory) and the
[`[memory]` settings](../engine/agents.md#memory).
