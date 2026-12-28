# Quickstart

This page takes you through a first session in the terminal UI: setting
cookie up with a provider and its models, asking for a change, approving the
tools it calls, reading the transcript, and coming back to the session later. It assumes `cookie` is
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
**Set up**; `/onboard` opens the same panel at any time:

1. Pick a [managed provider](extend/providers.md#managed-providers) and sign
   in, with an API key or a browser login.
2. Pick a default model, the model the root agents run on. A small model for
   subagents and a utility model for approval reviews and session titles are
   optional.
3. Optionally add an ACP agent, and MCP servers that need no login.
4. Optionally say where you will open Cookie from, such as your phone over
   Tailscale, so its links work there
   ([Remote access](daemon/remote-access.md)).
5. **Finish** writes the settings.

With only an ACP agent, sessions are not titled automatically and approval
reviews pass to you: those internal agents need a model provider. The daemon
keeps cookie's [official agents](extend/agents.md#official-agents) and
[official skills](extend/skills.md#official-skills) up to date by itself.
See [Setting up](clients/tui.md#setting-up) for every step, and
[`cookie onboard`](clients/cli.md#cookie-onboard) to set up from a terminal.

`/model` and `/agent` change the model and agent for the next run.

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
such as `ls` and `git status`, and asks before any other command. A session
starts in `auto-approve`: a reviewer model answers these asks against your
task and passes you, with its reason, the ones it will not decide.
Click the mode in the bottom bar to cycle it; in `ask` every ask comes to
you.

An approval appears above the status bar in place of the composer, showing
the command or the diff the call will make. Press `y` to allow it once, `a` to
allow it for the whole session tree, `n` to reject it, or `e` to reject it with
a note telling the agent what to do instead. See
[Approvals](clients/tui.md#approvals) and
[Permissions](concepts/permissions.md).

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
