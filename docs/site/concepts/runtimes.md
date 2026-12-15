# Runtimes and capabilities

A *runtime* is where a session's tools run. It offers one or more
*capabilities*, each a named set of tools with a self-declared kind, and says
whether the capability works in a workspace directory. A session *attaches*
the capabilities it uses; each attachment brings its tools into the session.

## The runtimes there are

| Runtime | Where it runs | Capability | Offers |
|---|---|---|---|
| `global` | inside the daemon, always | `global`, no workspace | top-level MCP servers, plugins, the memory tools, a fallback `web_fetch` |
| `local` | inside the daemon | `coding`, any directory on the daemon's machine | `read`, `write`, `edit`, `bash`, `web_fetch`, project skills, `AGENTS.md` |
| `[runtimes.<id>]` | a process the daemon starts from a template, typically `ssh host cookie runtime serve --stdio` | whatever it declares; `cookie runtime serve` offers `coding` | the same as `local`, on that machine |
| dial-in | a process that connects to the daemon's `/runtime` route, such as `cookie runtime serve --daemon` | the same | the same |

A new TUI session attaches `global` and `local`'s `coding` at the client's
directory; a new web session starts with `global` alone, and its runtime
cards, above the composer, pick others for the first message to create it
with. The runtimes panel (`/runtime`) attaches and detaches others between
runs, and in the TUI before the first prompt too. See
[Runtimes](../runtimes/index.md) for templates, dial-in, and lifecycles.

Every runtime other than the built-in ones speaks the
[runtime protocol](../reference/runtime-protocol.md), so a runtime of your own
can offer any tools; see [Write a runtime](../development/runtimes.md).

## Attachments and tool names

Each attachment has a session-unique name: `global` for the global runtime,
and for a workspace the runtime ID and the directory's name, such as
`local_web` or `labpc_api` (with `_2`, `_3`, … when taken).

**One machine offers each tool once.** A session may not have two
attachments on one machine that offer a tool of the same name, such as two
`coding` attachments of one machine, or the daemon's `local` and a TUI's
`client_<host>` on the same laptop: the second is refused, and another
directory there is reached by absolute path. A container or WSL runtime the
daemon groups with its host overlaps the host's `coding`; give it a machine of
its own with [`cookie machine unassign`](../clients/cli.md#cookie-machine).

**Tools are routed by machine.** A session that has `global`, or
attachments on several machines, publishes each runtime tool once, with a
`machine` argument choosing where it runs. Without it a call runs on the
tool's default machine, the first attached machine that offers it, which the
tool's definition and the system prompt name; attaching another machine does
not move the default, so the model's cached conversation stays valid. A
session created without `global` on one machine publishes its tools without
`machine`. A runtime tool never takes the name of a built-in or `global`
tool; one that would is left out with a configuration diagnostic.

Permission rules can target one runtime's tools with `action@runtime`; see
[Permissions](permissions.md#rules-for-one-runtime). A routed call is
checked against the runtime of the machine it runs on.

## Attaching from a session

A run attaches a machine to its own session with `attach_machine`, naming a
runtime capability from `list_runtimes` (`labpc/coding`) and the directory
to work in, and detaches one with `detach_machine`. Its tools join the
session at once, and the result says where they run and carries the
workspace's `AGENTS.md`. Both are checked as the `machine` action on the
target runtime, with the workspace as resource (`machine@labpc`): root runs
are allowed by default and subagents denied, and an agent document's own
`machine` key replaces that. `detach_machine` is refused while a background
call runs on the attachment. Clients attach and detach between runs, as
before.

## Moving files between machines

`transfer` copies a file or a folder to one of the session's machines, from
another of them or from an artifact of the session, such as a file the user
sent. The daemon relays the bytes, so the machines need not reach each other.
See [`transfer`](../reference/tools.md#transfer).

A workspace is stored canonical and absolute on its runtime's machine, and
shown as `~/…` under that runtime's home; see
[Instances and workspaces](../runtimes/index.md#instances-and-workspaces).

## Instances

Attaching a capability at a workspace opens an *instance* of it, shared by
every session that attaches the same capability there. The daemon never
attaches or delegates to a runtime that is offline; see
[Lifecycle and failures](../runtimes/index.md#lifecycle-and-failures).

When a TUI attaches to a daemon on another machine, its sessions still need
tools in its directory; it uses a runtime on its own machine, dialing in as
`client_<host name>` when there is none. See
[A client's machine](../runtimes/index.md#a-clients-machine).

## Delegating to runtimes

A root session decides where its subagents work: its `delegate_subagent`
takes `capabilities`, the runtime capabilities the child works through, such
as `labpc/coding` at `~/src/api`, and `list_runtimes` lists what there is.
Without `capabilities` a child inherits its parent's attachments. See
[Delegating to runtimes](../sessions/delegation.md).

## Machines

Each runtime reports the machine it runs on, and the daemon groups runtimes by
machine, remembering where a runtime ran while it is offline; see
[Machines](machines.md).
