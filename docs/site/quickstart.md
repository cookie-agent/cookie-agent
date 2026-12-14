# Quickstart

This page takes you through a first session in the terminal UI: setting
cookie up with a provider and its models, asking for a change, approving the tools it calls, reading the
transcript, and coming back to the session later. It assumes `cookie` is
[installed](install.md).

## Start in a project

Change to the repository the agent should work on and start cookie:

```sh
cd ~/src/my-project
cookie
```

No configuration file is needed. With no daemon running on this machine,
`cookie` runs one inside the process; the left of the bottom bar says
`standalone`, and the runtime and directory the session will work in follow
it. Sessions you create here work in this directory.

## Set up: model providers, an ACP agent, or both

Cookie is set up once an agent can run: either a connected model provider
and a `default_model` for its own agents, or an
[ACP agent](extend/acp-agents.md) such as Claude Code or Codex, which runs
with its own login and models. Until then the TUI shows a notice offering
**Set up** (or **Not now**, which it remembers for this machine), and
`/onboard` opens the same panel at any time. Its first step asks how agents
run, **model providers**, **an ACP agent**, or both, and shows only the
steps of what you chose:

1. **Provider.** Pick a [managed provider](extend/providers.md#managed-providers)
   and its sign-in: an API key, typed hidden, or a browser login. The
   connection is stored for your user and shared by every workspace. Several
   may be connected.
2. **Default model.** A searchable list of the connected providers' models,
   with their context size; choosing one offers its variants, the model's
   own default preselected, else `medium` when it has one. The root agents
   run on it. The web page's sheet makes the default, small, and utility
   models one **Models** step, the latter two under **Customize helper
   models**.
3. **Small model** (optional). The model of the subagents that carry out
   work, such as `worker` and `explore`; without it they use the default
   model.
4. **Utility model** (optional). A fast, cheap model for approval reviews
   and session titles; its variant picker preselects the model's first
   listed variant, the cheapest. Without it they use the session's model.
5. **ACP agent.** Claude Code, Codex, or Antigravity CLI fills in the
   command that launches it, with what each machine needs (the harness
   installed and logged in there, and Node.js for Claude Code and Codex);
   another ACP agent takes its own command. It runs **on every
   machine** or **on this daemon's machine only**. Adding it declares it at
   once, and **Check** starts it to see that it works. It follows the
   official `_acp` [template](extend/agents.md#templates), which tells it
   how to work inside cookie; you need no document for it.
6. **Tools** (optional). MCP servers that need no login: web search,
   library and repository documentation, and a browser (Playwright, on a
   machine you pick). Here you also choose the agent new sessions start
   with.

With only an ACP agent, sessions are not titled automatically and approval
reviews pass to you: those internal agents need a model provider.

There is no starter kit to install. The daemon keeps cookie's
[official agents](extend/agents.md#official-agents) (`primary`, the assistant
new sessions start with, `explore`, `worker`, and the internal ones)
and [official skills](extend/skills.md#official-skills) up to date by itself,
and **Finish** fetches the agents first when it has none yet. A document of
your own in `~/.cookie-agent/agents/` replaces the official one of its name.

**Finish** writes the settings, and stays disabled, with the reason, until a
provider and a default model are chosen, or an ACP agent is added.

The same steps run from a terminal against a running daemon, here or on
another machine (`--url` and `--token`, as for `cookie config`):

```sh
cookie daemon &                 # once; or the persistent daemon service
cookie onboard                  # numbered questions; `/` searches the lists
cookie onboard --yes --default-model anthropic/claude-opus-4-1:high \
               --utility-model deepseek/deepseek-chat
cookie onboard --yes --acp claude --acp-where every --acp-check \
               --mcp exa,context7 --default-agent claude
```

The web page offers the same as a first-run sheet, and Settings → **Set up
Cookie** reopens it. Whether the daemon is set up comes from its
configuration alone: setting `default_model` in `config.toml` by hand counts
the same, and disconnecting the last provider makes it ask again. See
[`cookie onboard`](clients/cli.md#cookie-onboard),
[default models](engine/configuration.md#default-models), and
[agents](extend/agents.md#models).

To use a model the catalog does not list, configure a
[custom model](extend/providers.md#custom-model-example) in `config.toml`.
`/model` chooses the model and its variant for the next run, and `/agent` the
agent: the default agent, `primary` unless `[agents] default` names another,
runs on `default_model`.

## Ask for something

Type a request in the composer and press Enter; Shift-Enter inserts a
newline. The agent reads files, edits them, and runs commands through its
tools, and the transcript shows each call as it happens. While it works,
Enter sends another message into the running conversation, and Alt-Enter
queues one for after the run (see
[Steering and queueing](clients/tui.md#steering-queueing-and-the-pending-strip)).
Esc twice, or `/cancel`, stops the run.

## Approve tools

The official `primary` agent reads and edits freely, runs read-only commands
such as `ls` and `git status`, and asks before any other command. A session starts in the `auto-approve` permission mode: the approval
reviewer answers these asks against your task and passes to you, with its
reason, the ones it will not decide.
Click the mode in the bottom bar to cycle it; in `ask` every ask comes to
you.

An approval appears above the status bar in place of the composer, showing
the command or the diff the call will make. Press `y` to allow it once, `a` to
allow it for the whole session tree, `n` to reject it, or `e` to reject it with
a note telling the agent what to do instead. See
[Approvals](clients/tui.md#approvals) and
[Permissions](extend/agents.md#permissions).

## Read the transcript

Click a tool row to expand it: its arguments, then its output, such as a
command's terminal output or an edit's diff with line numbers. The system
prompt, the `AGENTS.md` files the session loaded, and skills appear as
collapsed rows you can open the same way, so everything that went into the
model's context can be read. `/usage` shows the tokens and estimated cost of
the session and of the subagents it started. See
[Transcript details](clients/tui.md#transcript-details).

## Come back later

Quit with `/quit`, or Ctrl-C twice when nothing is running. Sessions are
kept: start `cookie` in the same directory again, open `/sessions`, and choose
the session to continue it. A past message's menu (click it) copies it,
reverts the session to before it, or forks a new session from it. See
[Sessions](sessions/index.md).

## Next steps

- **In a browser.** Run `cookie daemon`, then `cookie web --open`; see
  [Web](clients/web.md#opening-the-page).
- **A daemon that keeps running.** With `cookie daemon` running, every
  `cookie` on this machine opens on it and shares its sessions; see
  [Persistent daemon](daemon/persistent.md).
- **Without the TUI.** `cookie run "…"` runs one prompt for scripts and CI;
  see [Command line](clients/cli.md#headless-runs).
- **Your own agents.** Write agent documents with their own prompts, models,
  and permissions; see [Agents and presets](extend/agents.md).
