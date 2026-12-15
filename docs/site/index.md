# Cookie Agent

Cookie Agent is one home for all your agents. A daemon that stays on owns
your provider connections, sessions, agents, permissions, memory, and
schedules, and runs the models. Runtimes give its sessions their tools: the
files and shell of a workspace on this machine or another one, and external
agents such as Claude Code and Codex. Clients, the terminal UI, the web page,
and the command line, all speak one versioned protocol to the daemon, so
several of them can work in the same session at once.

```mermaid
flowchart LR
    subgraph clients [Clients]
        tui[Terminal UI]
        web[Web page]
        cli[Command line]
    end
    daemon["Daemon<br/>sessions, agents, providers,<br/>permissions, memory"]
    subgraph runtimes [Runtimes]
        global["global<br/>memory, MCP servers, plugins"]
        local["local<br/>coding on this machine"]
        remote["templates and dial-in<br/>coding on other machines"]
    end
    tui <-->|client protocol| daemon
    web <-->|client protocol| daemon
    cli <-->|client protocol| daemon
    daemon <-->|tools| global
    daemon <-->|tools| local
    daemon <-->|runtime protocol| remote
```

[Concepts](concepts/daemon.md) explains each piece.

## Three ways to start

**Just run it in a project.** [Install](install.md) cookie, change to the
repository, and run `cookie`. With no daemon running it starts one inside the
process, opens the terminal UI, and works on that directory. The
[quickstart](quickstart.md) walks through a first session.

```sh
cd ~/src/my-project
cookie
```

**Keep a daemon running.** `cookie daemon` serves its sessions until you stop
it, for example as a service. A plain `cookie` in any directory on the same
machine then opens the terminal UI on it, and `cookie web --open` opens the
same sessions in a browser. See
[Persistent daemon](daemon/persistent.md) and [Web](clients/web.md).

```sh
cookie daemon          # in one terminal, or as a service
cookie                 # in any project: the TUI on that daemon
cookie web --open      # the browser client, with the token
```

**Use tools on another machine.** A `[runtimes.<id>]` template starts
`cookie runtime serve --stdio` on another machine over ssh, so a session can
read, edit, and run commands in a repository there; or that machine dials in
with `cookie runtime serve --daemon`. See
[Runtime templates](runtimes/templates.md).

```toml
[runtimes.labpc]
command = ["ssh", "-o", "BatchMode=yes", "labpc", "cookie", "runtime", "serve", "--stdio"]
```

## Where to go next

- [Run a first session](quickstart.md).
- [Keep the daemon running as a service](daemon/service.md).
- [Work on another machine](runtimes/templates.md).
- [Write your own agent](extend/agents.md).
