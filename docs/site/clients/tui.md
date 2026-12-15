# Terminal UI

This page covers the terminal UI: starting it, the composer and its
attachments, the command palette, steering and queueing, the transcript, error
details, background calls, approvals, the runtimes panel, and the usage
dashboard. The [web client](web.md) works with the same daemon from a browser,
the [command line](cli.md) runs a prompt without a UI, and
[Persistent daemon](../daemon/persistent.md) covers running the daemon apart
from the TUI and how plain `cookie` finds one already running.

## Starting the TUI

Start in the workspace where the agent should operate:

```sh
cookie
```

When a daemon already runs on this machine, `cookie` opens the terminal
client on it (see [A daemon already running](../daemon/persistent.md#a-daemon-already-running));
otherwise it starts the engine and the terminal client together in one
process. The bottom bar starts with where the engine runs: the daemon's
address, or `standalone` (after the session's [project](#projects), while
no run is active). Its right end shows the permission mode, the session's
cost, its prompt cache (`🔥 41m` while warm, `🔥 …` until its lifetime is
known, `~` before an assumed TTL and a
`•` after the minutes when a compaction
[before it expires](../sessions/compaction.md#before-the-cache-expires) is
planned, `❄ cache expired` after; click it for the usage panel), and the
context's size (`over window` once it is larger than the model's window,
after a switch to a smaller model); on a narrow terminal the cost gives way
first, then the cache. With no session open and no draft, the bar says
`no workspace` where the workspace goes. While other sessions wait for you
(an approval or a question), a `✋ 2` badge before the permission mode
counts them; click it to open the one that waited last. On a terminal at
least 140 columns wide, a session sidebar at the left lists the pinned
sessions, those waiting for you, then the recent ones, marked `✋` (waits for
you), `⏳` (runs), or `●` (unread); click a row or press Alt+↑/↓ to switch,
and Ctrl+B to hide it or show it again. Under a session whose subagents
wait for you or run, a line counts them (`▸ ✋ 1 · ⠋ 4`): `▸`, `✋` or `⠋`
lists the waiting and running subagents below, each a click away, or hides
them again; with one subagent waiting, `✋` lists them and opens it. Ctrl+F opens a find bar in the
composer's place: it counts where your text shows in the conversation as it
is drawn (ignoring case; folded rows are not searched), Enter or ↓ scrolls to
the next hit and Shift+Enter or ↑ to the previous, and every hit in view is
tinted, the current one solid. Esc closes it. Configure the
[theme](../tui/theme.md) and [diagnostic filter](../tui/minimum_event_level.md)
in the independent client configuration.
When at least one model is available, select an agent and model if needed, type
a request in the composer, and press Enter. A new session starts on the
daemon's [default agent](../extend/agents.md#the-default-agent).
Every clickable element highlights under the mouse pointer; text fields, such
as the composer and picker searches, show their caret instead.

With no session open, the conversation pane lists the sessions that wait for
you (`✋`, with what they wait for), then the ones used last, each with its
agent, directory, and when it was last active. Click one, or use Up/Down and
Enter in the empty composer, to open it. While a session's history is on its
way, the pane says `Loading conversation…` with how many of its events have
arrived, and a bar once the replay knows how many there are.

Useful first commands, from the [command palette](#command-palette), are
`/sessions`, `/new`, `/model`, `/compact`, and `/cancel`. [Agent](../extend/agents.md) covers authored prompts and permissions.

Model fallback progress is local to the session. For a chain `[A, B, C]`, once B
commits a successful model turn after fallback, later turns and runs continue
from `[B, C]`. A later successful fallback to C leaves `[C]`. This survives
replay and restart, and the TUI updates its next-run model accordingly. A failed
attempt alone does not advance the durable selection; if every candidate fails,
the last accepted/successful starting point remains available.

Choose an earlier model in the picker, or use `cookie run --model ...` when
resuming, to explicitly restore its suffix. Explicit agent/preset choices take
precedence. New sessions use the configured starting selection; configuration
files and previous runs' frozen chains are never rewritten.


## Composer

Enter submits the composer, and Alt-Enter queues it (see
[Steering, queueing, and the pending strip](#steering-queueing-and-the-pending-strip)).
Ctrl-J inserts a newline in any terminal. Shift-Enter and Ctrl-Enter do too
where the terminal tells them from Enter: one that speaks the kitty keyboard
protocol (kitty, WezTerm, foot, Ghostty, recent iTerm2 and Alacritty), and
the Windows console. Elsewhere, such as macOS Terminal or tmux without
extended keys, they arrive as Enter and send the draft, so the empty
composer's placeholder ends in `ctrl+j newline`.
Arrow keys move by character or visual line; Ctrl-Left and Ctrl-Right move by
word. Ctrl-Backspace and Ctrl-Delete remove a word. Home and End move within a
line, while Ctrl-Home and Ctrl-End move to the start or end of the whole draft
(Ctrl-End at the draft's end jumps the conversation to its bottom).
Tab and Shift-Tab cycle the draft agent; Ctrl-T cycles the draft model's
variants, like clicking the bracketed variant in the composer title. In an
existing session the agent, model, and variant are the session's: once a pick
settles it is shared with every client attached to the daemon, whose drafts
follow it and say another client picked it. The latest pick wins. Ctrl-A
selects the whole draft; typing or pasting over a selection replaces it.
Ctrl-Z takes back the last edit that replaced or removed text in bulk:
typing or pasting over a selection, a paste, a cut, or a word delete, up to
twenty of them; sending the draft clears that history. The
composer keeps keyboard focus while you click around the conversation; only a
panel, the command palette, or an approval on top of it takes focus away.
Each session keeps its own draft, text and attached files: switching to another
session shows that session's, and switching back brings yours back. A new
session's draft (`/new`) is kept the same way until its first message creates
the session. Drafts stay in the TUI's memory and end when it exits.

The agent and model panels include search fields. Agent search matches agent IDs
and descriptions; model search matches display names and `provider/model_id`.
Both are case-insensitive. Use Down, Tab, or Enter to move from the search field
into the matching rows.

The agent panel lists the agents that cannot run now after the others,
dimmed, marked `✗`, and with why (no model, with the model field or provider
that is missing; no connected machine offering an ACP agent; a document
whose inherited one is not there yet); they cannot be picked. An agent you
turned off is not listed; the [agents' documents](../extend/agents.md) show
it.

On Unix, Ctrl+Z, when the composer has nothing to undo, suspends the TUI to
the shell as it would any terminal program, and `fg` brings it back with its screen redrawn. A TUI stopped some
other way, such as `kill -STOP` or an editor opened from `/config` or `/memory` being
suspended along with it, takes its terminal back and redraws when it is
continued.

### Attachments

`/attach` asks for the path of a file and attaches it to the next message
(see [Attaching media](../sessions/media.md)). Pasting text that is exactly
the path of one existing file, as a terminal pastes a file dropped on it,
asks whether to attach that file; Cancel pastes the path as text instead. The
TUI uploads the file to the daemon, which may run on another machine, so the
path only needs to exist where the TUI runs. An image, PDF, audio, video, or
text file goes up with its own type, even when the selected model does not
take it (a kind it does not accept, or one over its byte or pixel limit):
the status line says why, and each request then sends the file to a model
that takes it and its label to one that does not. Content the daemon does
not recognize, such as an archive, goes up as a file, and the model sees its
label, `[file report.zip attached to this user message ·
application/octet-stream · 3.2 MB · artifact 5f2c81d0 · not included; use
transfer to copy it to a machine you work on]`, and can copy it to a machine
with `transfer`. Only a file over the daemon's
25 MB upload limit is refused. The TUI does not shrink images. Each attachment shows on the composer's
bottom border as `📎 name · type · size`, followed by ` · linked` when the
model sees only its label but `read_artifact` or `transfer` can get at it,
or ` · can't read` when nothing the model has can; the daemon says which
(`attachment.delivery`), and the status line gives the reason when the file
is attached. While a file goes up its chip reads
`⇡ name · uploading ▰▰▱▱▱ 42%`, and Enter waits until every upload has
finished. Backspace at the start of the draft removes the newest chip, or
cancels its upload. A file that finishes going up while you look at another
session joins its own session's draft. A message may be attachments alone. A message taken
back from the pending strip, or handed back after it failed to send, returns
its attachments with its text.

The status line is the right end of the composer's bottom border, so it takes
no row of its own. A message there, such as why a key did nothing, shows for
five seconds and dims out; what you can already see happen (a cancel, a
rename, an answered approval) says nothing there. An error shows in red and
stays until you press a key or click once it has been on screen for a
second; hovering a control does not replace it. `/messages` (also `/errors`)
lists the last hundred status messages with the time each showed, errors in
red, so a long or vanished one can be read in full.

While the daemon is unreachable, a banner on the top row says so, with the
try and how long the connection has been down, and a **Retry now** button
that redials at once instead of waiting out the delay. The conversation under
it is dimmed, since it may be out of date; the bar says *disconnected*, and
why the last try failed stays in the composer's border until it is back.

Below 100 columns the TUI draws a compact profile. Overlays take the full
width, and the session picker takes every row between the pane's header and
the bar: each group (Pinned, Attention, History) is headed once, with the
agent and the day in columns at the right, and its actions shrink to their
keys (`^R rename`, `^D delete`, `^K read`, `^T pin`, `^A this dir`,
`^P project`), as they do on any screen too narrow for their full labels.
The bar leaves out the daemon's address and says
`^P commands`; the pane's header keeps the session's title while scrolled
up, with `↑ ^End` beside it. A tool's long code and output lines are cut at
the right edge with `…` instead of wrapping mid-word; a click on a cut line,
or on the note under them, shows the call's lines whole and wrapped, and
the note then cuts them again. Below 30 rows the approval panel drops its
blank rows, so the request's context stays in view.

## Keys

`/keys` (also `help`), or `?` in an empty composer, opens the key reference:
every binding below, by where it applies. Typing filters it, and Esc closes it.
`?` in its empty filter closes it and types a literal `?` into the composer.
The palette shows the same keys beside the commands that have them.

<!-- keys:begin (generated from crates/tui/src/ui/keymap.rs) -->
**Composer**

| Key | Action |
|---|---|
| `enter` | send |
| `alt+enter` | queue after this turn |
| `ctrl+j` | newline |
| `tab ⇧tab` | next / previous agent |
| `ctrl+t` | model variant |
| `↑` | take back the last message |
| `ctrl+z` | undo |
| `f6` | goal |
| `esc esc` | stop the run |
| `ctrl+c` | copy, stop, or quit |
| `ctrl+p /` | commands |
| `?` | keys (empty composer) |

**Transcript**

| Key | Action |
|---|---|
| `ctrl+o` | full / reduced transcript |
| `pgup pgdn` | scroll |
| `ctrl+end` | back to the bottom |
| `click` | open or fold a row |
| `ctrl+f` | find in the conversation |
| `alt+↑↓` | previous / next session (sidebar) |
| `ctrl+b` | hide / show the session sidebar |

**Pickers**

| Key | Action |
|---|---|
| `enter` | open the highlighted row |
| `↓ tab` | move to the results |
| `ctrl+r` | rename |
| `ctrl+d` | delete |
| `ctrl+k` | mark read / unread |
| `ctrl+t` | pin |
| `ctrl+x` | archive / unarchive |
| `ctrl+g` | archived sessions |
| `ctrl+a` | all directories |
| `ctrl+p` | project filter |
| `ctrl+o` | older sessions |

**Approvals**

| Key | Action |
|---|---|
| `y` | allow once |
| `n` | reject |
| `←→ enter` | choose, confirm |
| `e` | add a note |
| `d` | details |
| `esc` | cancel |

<!-- keys:end -->

## Command palette

Press `/` in an empty composer, or Ctrl-P at any time, to open the command
palette. The palette has its own search field: what you type there filters the
commands and never touches the composer, so a half-written message survives
opening, searching, and closing the palette. Up and Down move, Enter chooses,
and Esc closes. With an empty search the list starts with the commands you
used recently, then the common ones (`/sessions`, `/new`, `/model`, `/agent`,
`/compact`, `/cancel`, …); `/quit` is always last, so Ctrl-P then Enter never
quits. Rows whose command also has a key show it at the right. Matches rank
exact names first, then prefixes, then substrings.
Some commands have aliases, listed below, that match the search the same way
but are never shown in the list.

Commands that need input ask for it in a follow-up step instead of taking
typed arguments; `/rename` alone takes its title after it in the search.
Esc in a step returns to the command list with the search intact.

| Command | Action |
|---|---|
| `/new` | Choose the next root-run agent |
| `/preset` | Select the preset for the next root run and future new sessions; see [Agent presets](../extend/agents.md#agent-presets) |
| `/agent` | Choose the agent for the next run |
| `/agents` | The [agents panel](#the-agents-panel): official, ACP, and your agents with where each document comes from and why one cannot run; Enter customizes (a document of yours that inherits the official one, opened in your editor) or opens yours, `d` turns an agent off or on, `x` resets (deletes your document), `R` replaces (copies the official one whole); `x` and `R` ask once more |
| `/model` | Choose the model for the next run, then its variant; nothing applies until the variant is chosen, and Esc in the variant list returns to the models; each row shows, dimmed after its name, the ID an agent document's `models` writes for it (the model's `provider/model` key, the variant's ID, an ACP agent's option value), once when the name is the ID; for an [ACP agent](../extend/acp-agents.md), which chooses its own model, it lists the values of the agent's model option, and the title's bracketed variant (or ctrl+t) cycles its effort option; a new session's draft offers what the agent last started a session with |
| `/options` | Change the options of the session's ACP agent, such as its model, mode, and effort: pick an option, then a value; listed while the agent offers options |
| `/connect` | Connect or update a managed provider; Enter on a connected one opens its details, titled by its name with its ID dimmed and listing its available models (each name with its model ID dimmed beside it; ↑↓, PgUp/PgDn, Home/End, and the wheel scroll), where R reconnects (signs in again) and D disconnects |
| `/mcp` | Manage MCP servers; see [MCP servers](../extend/mcp.md) |
| `/runtime` (also `runtimes`) | Attach and detach the selected session's runtimes, or choose a new session's before its first prompt; see [Runtimes panel](#runtimes-panel) |
| `/files [path]` (also `browse`, `ls`) | Browse the files of the selected session's machine, at its first workspace or the path typed after it; see [Files](#files) |
| `/background` (also `bg`) | List and stop the selected session's background calls; see [Background calls](#background-calls) |
| `/queue` (also `pending`) | List everything that waits for the selected session's model, to open, take back, or dismiss; see [the pending strip](#steering-queueing-and-the-pending-strip) |
| `/config` | Edit the daemon's `config.toml` and agent documents in your editor, create and delete agents, reload hand edits (`r` or *Reload from disk*), and restart the daemon (`R` or *Restart daemon*, highlighted while a part waits for a restart); see [config.toml](../engine/configuration.md#changes-while-the-daemon-runs) |
| `/restart` | Restart the daemon, when idle or now; see [Restarting the daemon](#restarting-the-daemon) |
| `/onboard` | Set up Cookie: connect a provider and choose the default, small, and utility models; see [Setting up](#setting-up) |
| `/memory` (also `memories`) | Browse the daemon's memories by layer, edit one in your editor, create and delete memories, and see invalid files with the reason; see [Memory](../sessions/memory.md#managing-memory) |
| `/cron` (also `crons`) | List, create, edit, enable and disable, run now, and delete the daemon's cron jobs; see [Scheduled prompts](#scheduled-prompts) |
| `/cron new` | Schedule a prompt in the session on screen: opens a new job's form for it; listed only while a session is open; see [Scheduled prompts](#scheduled-prompts) |
| `/plugins` (also `plugin`) | Show each plugin's status, tools, hooks, and last failure, and restart one with `r`; see [Plugins](../extend/plugins.md#status-and-restarts) |
| `/mode` | Choose the permission mode from a list with what each does |
| `/permissions` (also `perms`) | Edit session permission overrides; see [Permissions](../extend/agents.md#permissions) |
| `/sessions` (also `resume`, `load`, `continue`) | Choose a session, rename or delete one, or list every directory's; see [Session picker](#session-picker) |
| `/project` (also `projects`) | Choose the project of the selected session, or of a new session before its first prompt; see [Projects](#projects) |
| `/share` | Make a [link](../sessions/sharing.md#sharing-a-conversation) that lets someone use the selected session as a guest, with the default 7-day expiry, and show its address: `/share <who it is for>` names it, and `/share` alone makes one for a guest with no name. Revoke it with `cookie share revoke` or in the web client |
| `/rename` (also `title`) | Rename the selected session: `/rename <title>` sets the title, `/rename --auto` goes back to the generated title, and `/rename` alone asks for the title in a field holding the current one; see [Renaming](#renaming) |
| `/skills` | Search user-invocable skills, pick one, then enter optional arguments; space switches the highlighted skill on or off for the agent (you can still run it); see [Skills](../extend/skills.md) |
| `/attach` (also `file`, `image`) | Ask for a file's path and attach it to the next message; listed once a model is selected; see [Attachments](#attachments) |
| `/usage` | Show selected-session and session-tree usage, under the session's ID (and a subagent's handle) |
| `/copy-id` (also `id`, `uuid`, `session-id`) | Copy the session's ID, which other sessions and the CLI reach it by, to the clipboard (through the terminal, as a selection copies) |
| `/about` (also `version`, `licenses`, `notices`) | Show this TUI's version and client protocol, cookie's license, and the third-party notices: every crate cookie is built from, with its license and source, and the license texts |
| `/messages` (also `errors`, `status`, `log`) | Show the last hundred status-line messages, oldest first, with the time each showed and errors in red |
| `/cancel` | Cancel the active run |
| `/goal` | Prompt for an objective and set the root session's goal; see [Goal mode](../sessions/goals.md) |
| `/compact` | Prompt for an optional focus, then compact the selected idle session |
| `/events` | Pick the diagnostic event filter from a list |
| `/transcript reduced`, `/transcript full` | Fold each reply's thinking and tool calls into one row, or show all of them; saved as `transcript` in `tui.toml`; see [Transcript details](#transcript-details) |
| `/agent-panel show`, `/agent-panel hide`, `/agent-panel auto` | Pin the agent panel shown or hidden for the current root session, or return it to following delegated agents (the default) |
| `/quit` (also `q`, `exit`) | Exit the TUI |

In a read-only session owned by another cookie process, commands that write to
the session (`/permissions`, `/runtime`, `/skills`, `/attach`, `/cancel`,
`/goal`, `/compact`, `/rename`, `/cron new`, `/options`) are hidden.

In a session of an [ACP agent](../extend/acp-agents.md), the palette also
lists the slash commands the agent offers, after cookie's own and marked
`(agent)`. Choosing one that takes input asks for it; choosing one sends
`/<name> <input>` to the agent. The agent picker lists the agents runtimes
offer with where the session would run them (`claude [on local]`); one that
cannot run there is dimmed with why (`[needs lab attached]`,
`[offered by lab, local: attach one]`, `[on lab · unavailable]`) and cannot
be picked. The
agent's plan shows in the transcript as a checklist (`[x]` done, `[~]` in
progress, `[ ]` pending), its own tool calls name it after their title and
fill in their arguments as the agent sends them, and its notices show as
`Notice` blocks. A message steered into the agent's running turn stays in
the pending strip until the agent takes it, then shows as any user message;
every ACP v2 agent can be steered; only a session last run by an ACP v1
agent of an earlier build says `queued: this agent can't be steered` in the
pending strip, the message waiting for the agent's next turn.

The composer only ever sends messages: text beginning with `/` is sent as a
prompt like any other. To start a message with `/`, open the palette and type
`/` in its empty search; the palette closes and a literal `/` lands in the
composer. A `/` typed after other text, as in a path, is always literal.

## Goal bar and details

Use `/goal` in a root session to set an objective. The bar above the
composer shows the goal's state, elapsed time, and how many requirements
are met. Only verified, completed requirements count. While the session
is waiting on background work, the bar shows the wait; this is not a pause
or a blocker. For a blocked goal, the bar shows what input is needed instead
of the objective. On narrow terminals, the status and controls take priority
over the summary.

Click the bar to open Goal details, or press **F6** to focus the bar, **Tab**
to move between details and the controls, and **Enter** to select one. Use
**Pause** on an active or waiting goal, **Resume** on a paused or blocked goal,
or **Cancel** on any unfinished goal. Pausing or cancelling the goal stops
its reminders, not a running command. Read-only sessions offer details but
no controls.

Goal details show the full objective, any blocker or completion evidence,
and the ordered requirements: `[ ]` pending, `[~]` in progress, `[x]` met.
Scroll with the mouse wheel, arrow keys, or Page Up/Page Down. Press **Enter**
or **Esc** to close. A completed or cancelled goal no longer takes up a bar
row; press **F6** or click **F6 goal** in the footer to reopen its details.

## Restarting the daemon

While the daemon's configuration lists parts that apply only after a
restart, a banner above the conversation says so, such as
`⟳ Restart needed to apply: plugins, runtimes`, with a *Restart daemon*
button. The button, `/restart`, and `R` or *Restart daemon* in `/config`
open the same confirmation:

- **Restart when idle** (Enter or `i`, the default) waits until no turn is
  running in any session and every background call has reported; you can
  keep sending meanwhile, and the restart waits for those turns too.
- **Restart now** (`n`) interrupts the running turns and ends the background
  calls; the confirmation says how many turns there are.
- **Cancel** (Esc) keeps the daemon running and returns to the panel it
  opened over.

Once the daemon announces the restart, the banner shows
*Restarting when idle… (2 running turns, 1 background call)* until the
connection closes, then
the TUI reconnects as after any dropped connection. A daemon not started by
`cookie daemon`, including the engine of `cookie --standalone`, cannot
restart itself and says so. See
[Restarting the daemon](../daemon/persistent.md#restarting-the-daemon).

## The agents panel

`/agents` lists the official agents, the ACP agents, the templates, and your
own agents, each with where its document comes from (`official 1.2.0`,
`customized` when your document inherits the official one, `replaced` when
yours replaces it whole, `follows _acp` for an ACP agent without a document)
and `cannot run` when the daemon says so; the lower pane says why, and
which actions the selected agent offers. Enter **customizes** an official
or ACP agent: the daemon writes `agents/<id>.md` with
`inherit: ../official_agents/<id>.md` (or the `_acp` template) and the
inherited keys as comments, and the TUI opens it in your editor; on an
agent you have a document of, Enter opens it. `d` turns the agent off or on
(`enabled: false` in your document); `x` **resets** it, deleting your
document; `R` **replaces** it with a copy of the official document, which
refreshes no longer change. `x` and `R` ask once more. See
[Inheriting an agent](../extend/agents.md#inheriting-an-agent).

## Setting up

When the TUI connects to a daemon that is not set up (neither a provider
connected and `default_model` naming an available model, nor an
[ACP agent](../extend/acp-agents.md) that can run; or its default agent
missing), a notice
takes the bar above the composer: what is left, then **Set up** and **Not
now**. Set up opens the onboarding panel; Not now hides the notice on this
machine (in `~/.cookie-agent/tui-state.json`) until what the daemon misses
changes. `/onboard` opens the panel any time, also on a daemon that is set
up. Every client sees the same state: finishing in the web client or with
[`cookie onboard`](cli.md#cookie-onboard) hides the notice here too.

The panel shows its steps as tabs, each done one with a check; ← and →
(or Tab) move between them, and a tab can be clicked:

1. **How agents run**: `1` toggles **model providers**, `2` **an ACP
   agent**; one stays chosen. The steps below follow the choice.
2. **Provider**: the connected providers with their count of available
   models. Enter opens the [connect panel](#command-palette) (`/connect`);
   it returns to the panel when it closes.
3. **Default model**: Enter opens the model list, searchable and grouped by
   provider; choosing a model with variants opens its variants, the model's
   default variant highlighted.
4. **Small model** (optional): the same list, for the subagents that carry
   out work; the variant list highlights the model's default variant.
5. **Utility model** (optional): the same list, for approvals and session
   titles; the variant list highlights the model's first listed variant,
   its cheapest.
6. **ACP agent** (the ACP path): `p` moves through the daemon's presets
   (Claude Code, Codex, Antigravity CLI) and **Another ACP agent**, whose ID, command,
   environment, and whether it
   [searches its own tools](../extend/acp-agents.md#tools-on-demand) `e`
   edits (Tab moves between them, Space toggles the last, Esc or Enter stops); `w`
   switches between every machine and this daemon's machine only. Enter
   declares the agent at once, and `c` checks each linked agent on each
   runtime that offers it (`acp.check`).
7. **Tools** (optional): a number adds or drops an MCP preset that needs no
   login; `r` picks the runtime tools that run a program run on, and `g`
   the agent new sessions start with.

`f` (or the **finish** button) sets everything up with `onboarding.run`,
which fetches the [official agents](../extend/agents.md#official-agents)
first when the daemon has none; while something is missing the panel says
what instead. The summary lists the settings written and offers a first
session on the daemon's default agent. `n` is
Not now, and Esc closes the panel.

## Steering, queueing, and the pending strip

While a run is active, a message can reach it two ways:

- **Enter steers.** The message enters a durable pending lane the model has not
  seen yet. At the next tool or completion boundary, pending messages join the
  running conversation in submission order as separate user messages.
- **Alt-Enter queues.** The message waits for the run to finish, then starts a
  new run of its own with the selection current when it was queued. Queued
  messages run one at a time, oldest first.

On an idle session both keys simply start a run. The daemon decides between
starting, steering, and queueing atomically, so a run that another client starts
or that ends while you type only changes which of those happens.

The `Pending` strip above the composer lists everything that came in for the
session and has not reached its model yet, in the order the model will get
it, whatever the session is doing: running, [held](../sessions/held.md), or
about to start a run
([the queue box](../specs/restart-recovery.md)). It draws
the session's live queue, so every client shows the same rows. One row per
item, each with a mark:

- `⏳` your steered messages and `⏭` your queued ones, which say at the
  end of their row that they wait for the current turn. Several clients can
  share one daemon (see [Architecture](../architecture.md)); a message
  another client sent is labelled with that client, such as
  `· tui-0192f3`. Click the row to take the message back into your
  composer for editing, another client's too, or press Up in an empty
  composer to take back your newest one. A queued message of yours has
  **send now** at the end of its row: it is taken back and sent again as a
  steer, so it joins the running turn at its next step.
- The messages producers sent: `↻` the restart notice, `↩` a subagent's
  report, `⚙` a background call's result, `✉` another agent's mail, `⏰` a
  cron job's prompt, `⚡` a webhook's event, `◎` a goal reminder, and a
  plugin's or a runtime's message with its source. Click the row to read
  the whole message in a panel (Up/Down and PgUp/PgDn scroll it, Enter or
  Esc closes it). They cannot be taken back into the composer, and only the
  restart notice can be dismissed, with the **dismiss** control at the end
  of its row; the next run then goes without it.
- A row whose run a retry's backoff delays says when that run starts
  (`· starts in 2m`).

The strip shows up to three rows; with more it shows two and `+N more`.
Click `+N more`, or type `/queue`, to open a panel listing every item: Up
and Down choose one, Enter (or a click) takes your message back or opens a
producer's message, `s` (or the row's **send now**) steers a queued
message of yours in now, and `d` (or the row's **dismiss**) dismisses the
restart notice.

Queued messages run only after the current run completes normally. If the run
fails or is cancelled, the queue is cleared, and each client gets its own unsent
messages, steered or queued, back in its composer, as it does with steered
messages a run never reached. This happens only for a run that ends while the
TUI is connected; replayed history never restores text, so opening or
reattaching to an old session leaves the composer alone.

A daemon restart mid-run, by a crash or a clean shutdown, clears nothing: the
session is [held](../sessions/held.md), and the queued messages and the steered
ones the run never reached wait for the next run, which Resume or your next
message starts, after the restart notice (see
[Restart recovery](../engine/sessions.md#restart_recovery)).

While a session is held, a banner above the strip says why, such as `Held —
stopped by you`, and after a restart `↻ Interrupted by a daemon restart`.
Click its **resume**, or press Enter in an empty composer, to resume it;
the strip below lists what that run will send, the restart notice first.

## Selection and clipboard

Drag in the conversation or composer to select text. Dragging above or below
the conversation scrolls it while the button is held, so a selection can run
past the visible rows. Ctrl-C copies the selected
text and clears the selection; Ctrl-X cuts only a composer selection. With no
selection, Ctrl-C cancels the active run, stopping the tool calls it is running
at once (see [Cancelling a run](../reference/tools.md#cancelling-a-run)); when
there is nothing to interrupt, pressing it twice within two seconds quits.
Pressing Esc twice within two seconds also stops the active run or
compaction: the first press says so in the status line, and while something
runs the bottom bar shows `esc esc to stop` in place of `ctrl+p commands`. Esc
clears a selection before it can count toward the double-Esc stop.

Conversation copy removes role gutters, borders, and code-fence chrome, so code
is copied as raw source. A line the pane wrapped copies as the one line it was:
a long shell command or paragraph pastes without the breaks the wrapping drew.

Every copy sends the text to the terminal as an OSC 52 clipboard escape, which
works over SSH when the terminal emulator supports it; the terminal never
confirms it, and some ignore it (GNOME Terminal and other VTE-based terminals,
tmux without `set-clipboard on`). When the TUI is not running over SSH, it
also hands the text to the desktop's clipboard command: `wl-copy` on Wayland,
`xclip` or `xsel` on X11, `pbcopy` on macOS, `clip` on Windows. The status
line says *copied* once that command took the text, and *sent to the
terminal clipboard* when only OSC 52 carried it. If nothing pastes, hold Shift
while dragging: most terminals then make their own selection, which their
copy keys copy, even while the TUI captures the mouse.

## Session picker

`/sessions` lists the root sessions of the directory the TUI started in.
Type to filter by title, and press Enter or click a row to open one.

Pinned sessions come first. **Attention** comes next: active sessions and
finished sessions that are still unread, together. A session waiting on a
background call or a subagent sorts with running sessions, even between
turns. **History** holds the rest, including finished sessions you've read.
Within **Pinned** and **Attention**, the newest incoming message from you
or the session's direct parent goes first. If no such message time is
available, the session's creation time is used. **History** is newest by last activity. Each group's day headings use
the same dates that determine its order. The delegation tree in the Agents
panel uses the same order among siblings, keeping each branch together.
In auto mode, a subagent waiting on a background call or another subagent
keeps the Agents panel visible, just as a running subagent does. Its row
shows `⏰` instead of `⏳` while it waits.

- The picker lists the sessions active in the last 30 days, and every
  pinned, unread, or busy one whatever its age. **Ctrl+O**, or the **Older**
  button that leads the row while there are older sessions, adds a month
  at a time ([where sessions are stored](../sessions/index.md#where-sessions-are-stored)).
- **Ctrl+A**, or the **All directories** button, lists every directory's
  sessions instead, each row naming its directory; press it again (the
  button now reads **This directory**) to go back. In the search field,
  Home still moves to the start of the text.
- **Ctrl+P**, or the project button beside it, filters by project: all
  projects, then each project oldest first, then the sessions in no
  project, then all again. The picker's title names the project shown.
  Each row names its project, with its emoji, before its agent.
- A session with subagents says how many after its handle, and how many
  of them run (`3 subagents, 1 running`), with a daemon of client
  protocol 1.119 or later.
- After its title a row shows `✋` while an approval or a question waits
  for you in the session or one of its subagents, else `⏳` while a run
  goes, `⏸` while it is held, and `⏰` while something will start its next
  run. A session a daemon restart interrupted shows an amber `↻` instead of
  the pause, also while the daemon has not opened it since the restart;
  the delegation tree shows it in the same place as `⏳`, in a cell as wide,
  so every title in the tree starts in the same column.
- A session a [cron job](#scheduled-prompts) started leads with a clock,
  🕒, before its title, and an unread one with `●`: it finished, or waits
  on an approval or a question, while nobody was there to see it
  ([unread sessions](../specs/unread-sessions.md)). Viewing it in a
  focused terminal you used in the last 2 minutes reads it, in every
  client. If it was already finished and unread when you opened it, it
  keeps its Attention priority in this TUI until you leave that conversation,
  even if you reopen the picker. It can still move within its group as the
  list changes. Otherwise opening a session gives it no special priority.
- **Ctrl+K**, or the **Mark read** / **Mark unread** button, marks the
  highlighted session read, or unread when it is read (with a daemon of
  client protocol 1.51 or later).
- **Ctrl+T**, or the **Pin** / **Unpin** button, pins the highlighted
  session, or unpins it when it is pinned (with a daemon of client
  protocol 1.66 or later). Pinned sessions lead the picker under **Pinned**
  day headings, each with 📌 before its title, and are listed
  whatever their age. A pin shows in every client
  ([session pins and filters](../specs/session-pins-and-filters.md)).
- **Ctrl+X**, or the **Archive** button, archives the highlighted session
  with its whole tree ([archiving](../specs/large-sessions.md#3-archiving-sessions-and-finished-subagents)).
  The daemon refuses while anything in the tree is still at work, and the
  status line says what. **Ctrl+G**, or the **Archived** button, lists the
  archived sessions instead, however old, each with when it was archived;
  there **Ctrl+X** (**Unarchive**) brings one back, and **Ctrl+G**
  (**Active**) returns to the others. The sidebar never lists archived
  sessions. When the buttons do not fit on one row they wrap onto two.
- **Ctrl+R**, or the **Rename** button, renames the highlighted session:
  a field holding its title opens over the search. See
  [Renaming](#renaming).
- **Ctrl+D**, **Delete** while the list has focus, or the **Delete**
  button asks to delete the highlighted session. The confirmation names
  the session and says how many subagent sessions go with it; **y** or
  Enter (or **Confirm**) deletes it, and **n** or Esc (or **Cancel**)
  keeps it. While it is open, the rows behind it do not respond to clicks.

Deleting removes the whole tree from disk: the session, its subagents, and
their messages, tool output, and attachments. It cannot be undone. The
daemon refuses while the session or one of its subagents is running, while
another cookie process owns it, and when it changed since the picker showed
it; the status line then says why. A daemon older than client protocol 1.5
cannot delete sessions, and the TUI says so instead of asking. When the
session you are viewing is deleted, from this TUI or another client, the
TUI leaves it for a new session, as it does when it starts without one. See
[Delete](../sessions/index.md#delete).

### Archived sessions

Opening an archived session, from the picker, the sidebar, the Agents
panel, or a link, shows its **Archived page** in place of the conversation
and the composer: its title, agent, when it was archived, and its final
result. The page's one action is **Unarchive** (Enter, `u`, or the
button); the arrows and Page Up/Down scroll the result. Once unarchived,
the session opens as any other. Nothing reads an archived session's
conversation until then. When another client archives the session you are
viewing, its page takes the view; when another client unarchives it, it
opens again.

In the Agents panel, a session's subagents list the running ones first
(running, waiting for you, queued, or with background work, or with such a
subagent below them). The idle and archived ones fold behind one line,
`3 idle · 2 archived · show`; click it to list them, and again (`hide`)
to fold them. The subagent you are viewing always shows.

## Renaming

A session's title is generated from its first messages (see
[Session Title](../engine/sessions.md#session_title)); a title you set replaces it.

- `/rename Fix the parser` sets the selected session's title.
- `/rename --auto` drops your title for the generated one again.
- `/rename` alone, and **Ctrl+R** in the session picker, open a field
  holding the current title. Enter saves it; Enter on an emptied field
  goes back to the generated title, and Esc keeps the title as it was.

The title can be up to 512 bytes, without line breaks; a longer one stays
in the field with the reason in the status line. Every client sees the new
title at once. A session you have not sent a first message to yet has
nothing to rename.

## Projects

While no run is active, the bottom bar starts with the session's
[project](../concepts/projects.md): its emoji and name, or `no project`.
That covers a session you have open and a new session before its first
prompt. An emoji counts as two columns. Click the name, or choose
`/project`, for the project picker: the projects, **No project**, and
**New project…**, which asks for a name and creates the project.

- **An open session** moves to the project you pick with
  `session.project.set`, even while it runs; its runtimes and agent stay.
  A subagent belongs to its root session's project, so select the root to
  move it.
- **A new session** is created in the project you pick. A project whose
  defaults name runtimes gives them to the draft, and the bottom bar shows
  their workspaces before you send anything; otherwise the draft keeps the
  usual runtimes. Its default agent and preset become the draft's, with
  the agent's own model; an agent that is gone, or cannot start a session,
  leaves the usual one, and the status line says so.

A new session belongs to no project unless you pick one; `cookie --project
<name>` starts in one, and nothing is ever picked from the directory the TUI
started in. A daemon older than client protocol 1.8 keeps no projects, so
the bar names none and `/project` is not offered.

## Message and reply menus

Click a past `You` message to open its action menu. Use Up/Down and Enter, Esc
to close, or the `c`, `r`, and `f` accelerators.

- **Copy** writes the original message text to the clipboard.
- **Revert** asks for confirmation, removes that message and everything after
  it from the session (including subagents it started), and restores the
  message text to the composer. If the session gained events since this view
  last showed it, for example a turn another client started, the revert is
  refused so nothing unseen is deleted; review the new turns and revert again.
- **Fork** edits the message in a fork: it creates and selects an
  independent session that ends just before the message, with the message's
  text in its composer.

A reply's footer shows the context it left behind and its cost; hover a
finished reply's footer to see its generation speed (`⚡ 42.1 tps`) as well.
A finished reply's footer ends in `⋯`; click it for the reply's menu:
**Copy** writes the reply's markdown source to the clipboard, **Revert**
removes everything after the reply (the last reply has nothing after it, so
it offers no revert), and **Fork** creates a session that ends with the
reply. A compaction's row ends in `[revert]`, which asks to
revert to before the compaction. See [Revert](../sessions/index.md#revert)
for where each cuts.

Assistant and tool rows keep their normal expand/collapse behavior and do not
open the menus.

## Transcript details

Once a session has two or more machines, attached or in its past calls, each
call that ran on one names it in a column on its row, as does its approval, and a
folded row lists the machines its work touched.

By default the transcript is **reduced**: each reply's thinking, tool calls,
and the text written between calls fold into one row above the reply,
`▸ Working… 42s` while it works, with the latest line it wrote or thought
under it, then the call running now, or while no call runs the calls so far
(`3 tool calls · 1 failed`); then `▸ Worked for 1m 23s · 7 tool calls`.
The pictures, videos, and PDFs the agent's calls returned to it are counted
on the row (`· 3 images, 1 video`) and named on one line under it,
`🖼 screenshot.png · loss.png · rollout.mp4  ↗ open`, each file once, `+N`
for those that do not fit (while the agent works, the oldest, so the newest
stays named; a new name draws dim for a moment). Clicking a name opens that
file in the web page, and `↗ open` the first, when the TUI knows the page;
without one, a name opens the work at the call that returned it. The line
hides while the work is open.
Click the row to open the work, and again to fold it. An open row keeps the
hover's colour, and once you scroll past it while its work still fills the
top of the pane, it stays pinned there; clicking it there folds the work
and brings the row back to the top. A call waiting for your approval stays
outside the fold.

A call that waits says on whom. Waiting for your approval, its row, the work
row's call line, and the bottom bar say `✋ waiting for your approval` in the
warning colour. While the [approval reviewer](../extend/agents.md#the-approval-reviewer) decides
a call, its row says `◐ reviewing… 4s`, counting from the request, and the
bar `reviewing 1 call… 4s`. Ctrl-O, `/transcript full`, and
`/transcript reduced` switch between the reduced and the full transcript,
which shows every thinking block and tool call, and save the choice; see
[Transcript](../tui/transcript.md).

The conversation follows new output while it rests at the bottom. Scrolling up
(the wheel, Page Up, the scrollbar) stops following at once, and the title says
`↑ scrolled · ctrl+end: bottom` until you scroll back to the bottom or send a
message (steered or queued too): output that streams in, or a block that folds
below, never moves a scrolled-up view. When output arrives below it, a
`↓ new output` marker shows on the pane's bottom edge; click it to jump to the
bottom. Ctrl+End jumps there too once the composer's cursor is at the end of
the draft (always, for an empty one); before that it moves the cursor there.
Each session keeps its place: switching to another session and back returns
to the row you were reading, and a session you left at its bottom comes back
following its output.

System prompts, AGENTS.md context, loaded skills, context compaction
checkpoints, plugin-injected messages, and committed media parts appear
collapsed by default. An AGENTS.md row appears at a run whose loaded context
differs from the previous run's: the first load, a change, or loading again
after a run without AGENTS.md. A run that reloads identical files adds no row.
A run's loads make one row, as they make one turn for the model: its header
names the files, and expanded, it shows the turn as the model reads it, the
instructions around the files and each file's `<contents from=…>` tag
included. A compaction row opens to the summary in the frame the model reads
it in. A skill row shows the skill's source path, arguments, and rendered
body. An AGENTS.md file skipped for size appears as a warning row. A reply an
interrupt cut off with content left says `model interrupted` and quotes the
marker later requests follow it with, `[Response interrupted — it was cut off
before it finished]`.

Everything else the engine adds to the model's input has a collapsed row too,
whose body is the exact text the model reads: the memory snapshot (`🧠 memory ·
42 lines`, again whenever the snapshot changes, and a row saying so when memory
leaves the model's context), and the parent's conversation a subagent starts from (`context from the
parent · 4 turns`). What cookie gives an ACP agent's session shows as its
system prompt row, `appended system prompt · claude`, or `system prompt
(sent as user message) · claude` for an agent that takes no system prompt,
with its memory in the memory row. The deferred tools announcements are
the exception: the expanded tools row lists the searchable tools after
`Searchable [see full prompt]:`, each coloured by its group, and a click on
`[see full prompt]` opens them in a panel, every announcement since the last
compaction as the model reads it. Under a tool call's output, its row
shows what the result sent the model beyond the tool's own output: a [loop
warning](../engine/models.md#loop_warning), each message the tool emitted, and, once
the output left the model's context, the marker the model reads in its place.
These bodies are bounded like system prompts. A session's system-prompt
row remains hidden until its first run starts, then identifies the agent from
the latest run snapshot. If the next-run draft uses another agent, the row also
shows `next: <agent>`. Click one of these rows to show or hide its text or
metadata. Expansion state is kept separately for each session. Expanded system
prompts, skill bodies, and each AGENTS.md file are display-bounded to 256 lines
or 32 KiB of sanitized text;
compaction, plugin-message, and media bodies are bounded to 64 lines or 8 KiB.
Oversized content ends with a truncated-lines indicator while the complete data
remains in session state.

Expanding a tool row opens its title block: the header, followed by the rest of
the call's title and primary argument when the collapsed header had to shorten
them. The whole title block is one click target. A row's icon comes from the
tool's hint (shell, file read, file edit, fetch, search, delegation, and so on;
any other tool gets the hammer), never from its name, so a plugin or MCP tool
shows the same way a built-in one does when it describes itself the same way.
The header shows the call's title, and its primary argument after it unless
the title already names it. A header too narrow for the argument cuts it at
the end, except a file tool's path, which keeps the file name and the
folders that fit before it (`…/transcript/wrap.rs`). While a call runs, its
latest progress message follows the title.

Expanded tools use ordinary text colours and end with a blank row: a grey
title block over a lighter grey panel. The panel shows the call's argument
blocks (a command, a URL) under a muted `arguments` label, leaving out what
the header already says: a block whose text is the header's primary argument
or the text its title quotes, and a key/value row that only repeats the
primary argument. A block that says more, such as a long command the header
shortened, stays. Then comes what the call shows, drawn by the kind of each
block rather than by which tool sent it:

- **Diffs** name how the file changed (`created`, `modified`, `deleted`, or
  `renamed`), its path, and the lines added and removed, then each hunk with
  real file line numbers and `+`/`-` markers in a gutter, added and removed
  rows on the theme's diff tints, highlighted by language. A diff too large to
  carry its lines shows the counts alone.
- **Terminal output** draws the program's SGR colours (fitted to the
  terminal's colour depth, and none under `NO_COLOR`), stderr in the warning
  tone unless the program coloured it, and the exit code below, red when it
  is not zero. It grows while the command runs. A carriage return redraws
  its line as a terminal does, so a progress bar ends as its last state
  rather than every state joined; while the command runs, a line it keeps
  redrawing shows its newest state on a new row about once a second.
- **File excerpts** and **code** show file line numbers and are highlighted
  by language; **JSON** is pretty-printed; **markdown** renders like the
  assistant's text; **tables** and **key/value** lists align their columns.
- **Media** shows a chip, `📎 name · type · size`; a **link** its label and
  address; a **session reference** a row you can click to open that session.

A call without argument blocks shows its raw arguments instead, and only when
the diagnostic filter is `info` or `debug` (see `/events`). Output beyond the
row budget ends with `… N more lines (click to expand)`. A block the tool had
to cut says how much is missing, and when it names its complete content (a
long command's stdout, a large diff), `click to load the full output` reads up
to 1 MiB of it from the daemon and shows it in place of the cut rows; click the
row under it to put it away again.

**Math** in replies and messages, TeX between `$…$` or `\(…\)` within a line
and `$$…$$` or `\[…\]` on lines of its own, shows as Unicode: `\alpha^2 + x_i`
reads `α² + xᵢ`, `\frac{1}{2}` reads `½`, and `\mathbb{R}` reads `ℝ`. Displayed
math is laid out in two dimensions, indented under the text: fractions stack
over a rule, the limits of a sum stand above and below it, and matrices,
`cases`, and `aligned` rows line up in columns between tall delimiters. A
formula laid out on several lines is cut at the window's edge rather than
wrapped. A command the TUI does not know shows as written. A `$` that opens
math must touch the formula (`$x$`, not `$ x $`), so prices such as `$5 and
$10` stay text, and math in code stays code.

**Markdown** in replies and messages keeps its structure as the window wraps
it: every row of a quote keeps its `> ` bar, a list item's wrapped rows hang
under its text, a nested list stands under its parent item's text, and code
blocks and tables inside a list item stay indented with it. A GFM alert
(`> [!WARNING]`) shows its kind on a line of its own. A link shows where it
goes after its text, as `text <https://…>`, unless the text is the address,
as for `<https://…>` or a plain `https://…` URL in the text, which is a link
too (never in code or math). A click on a URL anywhere in the conversation
opens it in the browser, the whole address even where it wraps onto the next
row, and the pointer highlights it first. A `<br>` breaks the line, in a
table cell too; a `<details>` block shows its summary in bold and its text;
other HTML shows as written. Footnotes show their label: `[1]` where the text
cites one, and before its definition, which hangs behind it. Text in
Chinese, Japanese, or Korean fills each row and breaks between any two
characters, never before the punctuation that follows one.

A user message longer than 12 rows shows its first 12 and a row
`… N more lines (click to expand)`; a click shows the rest, and the row under
it, `▴ click to collapse`, folds it again.

OpenAI Responses turns can retain opaque continuation witnesses for provider
metadata such as message phase, annotations, and logprobs. Keep these parts
alongside native replay data when preserving or restoring history. Internal
agents validate the transport parts while using the text for summaries,
approval decisions, and titles. Older saved turns may lack witnesses that were
not captured at the time; historical events are not rewritten to invent them.

When switching models (for example, between two ChatGPT models), the new
model continues from the visible messages and the tool calls and results,
without the old model's encrypted reasoning. This also holds in the middle of
a tool loop, such as when a run falls back to another model. The transcript
is not rewritten and the old calls do not run again. A selection made while a
tool is running or awaiting approval does not change the model handling that
work.

### Assets

A reply's `<attach …/>` tag ([Assets and attachments](../sessions/assets.md))
shows as `📎` and the file's name in the text. Under the text, each
attachment has a line: its title, file, type, and size, then a link into
the daemon's web page, such as
`↗ http://127.0.0.1:7419/#session=<id>&asset=asset_3f9a1c2e` or
`…&attachment=<sha256>`: click it, or press Enter on it, to open it with
the system opener, or copy it. One that waits for you shows *Allow* and
*Deny*, and one that failed says why. The link uses the daemon's
`[server] page_url` when it has one, else the address the TUI reached the
daemon at, and never carries the token. A TUI with a daemon inside its own
process has no web page: it says to open the web client instead.

## Error details

When the daemon refuses a request, the TUI's status line and the CLI show its
message, a sentence a person can act on, and then its hint, what to do next.
Every refusal also has a stable code (see [Errors](../reference/errors.md)).
Technical detail, such as the upstream cause or a path, is shown on request:
the TUI adds an error row to the session you are viewing whose first line is
the error and whose collapsed rest, behind `▸`, is the detail; the CLI prints
it with `--error-details`, an option of every command.

Run failures show a concise headline followed by available model/provider identity,
HTTP status, provider code, request ID, and response body. The same diagnostics
are retained in session events and shown on replay. Model fallback and internal
agent failures also include the available response diagnostics. Warning and
error rows lead with 🚨 or ❌ instead of a badge row. A multiline diagnostic row
shows only its first line, behind a `▸`; click it to show the rest, such as a
response body. A warning or error identical to the row before it counts on that
row (`repeated 6×`) instead of adding a copy, so a retry loop hitting the
same provider error stays one row; this includes subagent rows shown in an
ancestor's transcript. For a failed tool, expand the tool row for its display
output.
Failed tools show their failure reason before their bounded inline output, even
when they supplied separate display text. Tools with usable output do not add a
separate TUI error row; output-less failures still do. A bash command's non-zero
exit code is normal result data, not a tool failure. Genuine execution failures
such as timeouts remain failures. Bounded diagnostics prioritize exit status, source context, and
diagnostic streams such as stderr. Each stream gets space for its beginning and
end so loud stdout cannot hide a later failure cause. MCP connection failures
appear in `/mcp`; plugin initialization and RPC
failures preserve operation context and selected cause fields. Configuration
errors identify invalid settings and, for file/parse failures, available paths
and locations without printing configuration source lines.
Transport failures retain send/receive context for pending calls and appear as
connection diagnostics in the TUI. Rejected WebSocket handshakes show a bounded,
response body with its content preserved when supplied, without printing response headers.

Response bodies are capped at 4,096 UTF-8 bytes with a truncation marker. JSON is
formatted for reading; plaintext and HTML gateway errors remain plain text.
Terminal controls and Unicode format controls are stripped or replaced with spaces;
newlines and tabs are preserved. The application does not redact credential-like
text, sensitive field names, header records within a response body, or echoed
secret values. It does not add request headers or credential-store dumps to
diagnostics. MCP OAuth failures likewise preserve bounded response bodies and
authorization error descriptions. Retained diagnostics have the same access and
persistence rules as other session events.

The pinned model SDK preserves sanitized HTTP error-body text for OpenAI,
OpenAI-compatible, Anthropic, Google, Google Vertex, Bedrock, Azure, and Cohere.
SDK body retention is bounded to 64 KiB; the application further sanitizes and
bounds displayed and persisted body diagnostics to 4 KiB. The pinned SDK still
redacts some provider response fields before the application receives them; the
application preserves the text it receives and cannot recover replaced values.
A body is available only when the provider
returned one: validation, connection, or cancellation errors may have no HTTP
response body. Missing detail is not reconstructed or fetched with another API
request.

`cookie run` reports failures on its own streams; see
[Failure diagnostics](cli.md#failure-diagnostics).

Internal tracing logs are off by default. Setting `RUST_LOG` (for example
`RUST_LOG=debug`, using `tracing-subscriber` filter syntax) writes them to
stderr, never stdout, so they cannot mix into `cookie run` output or the daemon
ready line. The TUI draws on the same terminal, so redirect stderr to a file
when logging a TUI session: `RUST_LOG=debug cookie 2>cookie.log`.

## Live tool output

Expanded command rows show sanitized stdout and stderr while the command runs,
with the call's latest progress message above them. The live display is capped
at 64 KiB. On completion, failure, cancellation, or interruption, the same row
swaps to the call's result display; a call that ended without one keeps what it
showed while running. Reopening a session renders only that committed
content. Assistant text follows the same rule: streamed partials are replaced
by the committed turn.

## Scheduled prompts

`/cron` opens the daemon's [cron jobs](../sessions/scheduling.md): prompts it
fires on a schedule, into a session or into a new session per fire. Each row
shows the job's name (or the start of its prompt), its schedule read plainly
(`every day at 03:00`, `every Monday to Friday at 09:30, once`, `once at
2026-10-23 03:00`), how long until its next fire, its target (the session's title, `subagent
<title>`, or `new session · <agent>`, then ` · <project>` when the new
sessions go in a project),
whether it is enabled or why not (`finished`, `failed 3 times in a row`,
`disabled by you`), and what its last fire did. Under the list, **Details**
gives the selected job's target and, for a job an agent made, the session
it was created in, both by title; a click on either, or `o` and `c`, shows
that session's transcript. Then come its schedule, run count, delivery,
template (with the new sessions' project by name, or `no project`), and
prompt. **History** lists its fires, newest first, each with
its outcome and how its run ended. The title says when the daemon's firing is off (`[cron]
enabled = false`).

Up and Down select a job, or click its row. Each action is a key and a
button below the panel:

| Key | Action |
|---|---|
| `e` or Enter | Edit the selected job |
| `n` | Create a job: into the session on screen, or, with none open, into a new session per fire |
| `t` | Enable or disable the selected job |
| `r` | Run it now; the status line says what the fire did |
| `d` | Delete it, after `y` confirms; its run sessions stay |
| `o` | Show the transcript of the session it fires into |
| `c` | Show the transcript of the session an agent created it in |
| Esc | Cancel a confirmation or a refused form, else close the panel |

`/cron new` in the command palette opens a new job's form for the session on
screen directly: a root session is targeted as a session, a subagent's as a
subagent.

A job is created and edited as a short form in `$VISUAL` or `$EDITOR`, as
`/memory` and `/config` edit theirs: `key: value` lines, then the prompt
after a `---` line. Lines starting with `#` explain the fields and are
ignored.

```text
name: Nightly dependency check
schedule: 0 3 * * *
max_runs: 0
target: new
delivery: queue
agent: builder
model: deepseek/deepseek-flash[high]
permission_mode: ask
project: cookie-agent
---
Check for outdated dependencies and open a summary.
```

- `schedule` is five cron fields in the daemon host's local time, a delay
  (`in 20m`), or a time (`at 2026-10-23T03:00:00Z`).
- `max_runs` applies to cron schedules: a whole number, 0 or less for no
  limit; left empty, the job fires once.
- `target: session` fires into the session the form was opened for (or the
  job's own session when editing); `target: new` starts a session per fire.
- `delivery` (`queue` or `steer`) applies to a session target; `agent`,
  `model`, `permission_mode`, and `project` to a new-session target. `model`
  pins `provider/model` or `provider/model[variant]`; empty, the agent's own
  chain runs. `permission_mode` empty means `auto_approve_n`. `project` is
  the project the sessions go in, by name, or `no project`; a new form
  offers the session on screen's project.
- `thread_key` (new-session targets) is a time format of the fire's local
  time, such as `%Y-%m-%d` for one session per day: later fires with the
  same key go into that session with `delivery`. A constant such as `main`
  keeps one session. A thread prompt, sent once to each session the job
  creates and again after each compaction, goes after a `--- thread prompt`
  line below the prompt. **Details** says which thread the next fire goes
  to.
- `title` (new-session targets) is what the sessions are called in place of
  the job's name, the thread key or the time still following it; empty for
  the name. `title_auto: yes` leaves each session to the
  [automatic title](../engine/sessions.md#session_title) instead.

A new-session job's template starts from the session on screen: its agent
and preset (the agent you picked for its next run), its project, and the
directory the TUI started in; with no session open, from the agent a new
session would get. Saving unchanged text creates or changes nothing, and an
edit sends only the fields it changed. A form the TUI cannot read, or that
the daemon refuses, stays open with the reason: `e` edits it again as you
left it, Esc drops it. The panel refreshes when any client or agent changes a
job. A daemon older than client protocol 1.15 keeps no jobs: `/cron` says so,
and `/cron new` is not offered. See
[Scheduling prompts](../sessions/scheduling.md) for how jobs fire.

## Webhooks

`/webhooks` opens the daemon's [webhooks](../sessions/webhooks.md): URLs
that turn each request they accept into a message in a session, or into a
new session per event (or per thread key). Each row shows the webhook's
name (or `Webhook <id>`), its target, whether it is enabled or why not, its
check (`URL only`, `GitHub signature`, …), what its last event did, and its
request counts. Under the list, **Details** gives the selected webhook's
target and, for one an agent made, the session it was created in (a click,
or `o` and `i`, shows that session's transcript); then its URL, with a
warning when the address works only where cookie's page can be reached
(set [`[public] url`](../engine/server.md#public) for senders on the internet), its
check, delivery, template, thread key, filter, limits, counts, prompt, and
thread prompt. **Events** lists what it received, newest first; a click on
one, or `v` for the newest, opens its request (method, headers without the
secret ones, and the body, JSON pretty-printed), where ← and → step through
the events, ↑ ↓ and Page Up/Down scroll, and Esc goes back. The title says
when the daemon's receiving is off (`[webhooks] enabled = false`).

Up and Down select a webhook, or click its row. Each action is a key and a
button below the panel:

| Key | Action |
|---|---|
| `e` or Enter | Edit the selected webhook |
| `c` | Copy its URL to the clipboard |
| `p` | Send it a test event; the status line says what it did |
| `v` | Open its newest event |
| `t` | Enable or disable it |
| `r` | Show its secret (for a webhook with a check) |
| `k` | Make a new secret, after `y` confirms; the old one stops working at once |
| `u` | Give it a new URL, after `y` confirms; the old one stops working at once |
| `d` | Delete it, after `y` confirms; its sessions stay |
| `n` | Create a webhook that delivers into the session on screen |
| `s` | Create a webhook that starts new sessions |
| Esc | Cancel a confirmation, a refused form, a shown secret, or an open event, else close the panel |

`/webhooks new` in the command palette opens a new webhook's form for the
session on screen directly: a root session is targeted as a session, a
subagent's as a subagent.

A webhook is created and edited as a short form in `$VISUAL` or `$EDITOR`,
as `/cron` edits its jobs: `key: value` lines, then the prompt sent with
every event after a `---` line, and for a webhook that starts sessions the
thread prompt after a `--- thread prompt` line. Lines starting with `#`
explain the fields and are ignored. The target is fixed when the form
opens.

```text
name: GitHub issues
delivery: queue
agent: builder
model:
permission_mode:
project: cookie-agent
thread_key: json:/issue/number
title: Shop issues
title_auto: no
check: github
secret:
filter: header:X-GitHub-Event=issues,issue_comment
filter: json:/action=opened,created
headers: X-GitHub-Event
max_per_hour: 60
max_concurrent: 2
max_consecutive_failures:
---
A new event on the issue: act on it if it needs anything.
--- thread prompt
You look after one GitHub issue. Keep its labels right.
```

- `check` is empty (the URL alone), `github`, `standard`, `bearer`, or
  `hmac_sha256 header=<name> encoding=hex|base64 prefix=<text>`. Leave
  `secret` empty to have the daemon make one: it is shown once after the
  save, where `c` copies it and Esc hides it. `r` shows it again later.
- `filter` may repeat; every line must match an event.
- `project` (new-session webhooks) is the project the sessions go in, by
  name, or `no project`.
- `thread_key` is `json:/pointer` or `header:Name`: events with the same key
  share a session, and later ones go into it with `delivery`.
- `title` is what the sessions are called, at most 96 characters, followed
  by ` · ` and the thread key or the arrival time (`Shop issues · 42`);
  empty for the webhook's name. `title_auto: yes` lets the model name each
  session after its first turn instead.
- Limits left empty take the daemon's defaults; 0 or less means no limit.

A new-session webhook's template starts from the session on screen, as a
cron job's does. Saving unchanged text creates or changes nothing, and an
edit sends only what changed. A form the TUI cannot read, or that the daemon
refuses, stays open with the reason: `e` edits it again, Esc drops it. The
panel refreshes when any client or agent changes a webhook. A session a
webhook started shows ⚡ before its title in the session picker, and a
thread prompt in a transcript is labelled with the webhook or cron job that
sent it instead of as yours. A daemon older than client protocol 1.96 keeps
no webhooks: `/webhooks` says so, and `/webhooks new` is not offered.

## Forwards

`/forwards` opens the daemon's [forwards](../sessions/forwards.md): a
machine's web app served at the daemon's address, and TCP or UDP ports of
one machine carried to another. Each forward shows its handle, kind, title
(or route), status, when it ends, its connections and bytes, and where it
is reached. The list refreshes whenever a forward changes, and the bottom
bar shows `⇄ <count>` while any forward is active.

Up and Down select a forward, or click its row:

| Key | Action |
|---|---|
| Enter or `o` | Open a web forward's app in the browser; the browser reaches it once it has opened cookie's web page |
| `e` | Change when it ends: the next of 1 hour, 24 hours, 7 days, and never, counted from now |
| `s` | Make a 7-day public link to a web forward and copy it |
| `d` | Delete it, after a second `d`; its connections close and its links end |
| `n` | Make a forward: a form in your editor, with its kind, target, where a TCP or UDP one listens, its title, and its expiry |
| Esc | Close the panel |

A daemon older than client protocol 1.109 keeps no forwards: `/forwards`
says so.

## Files

`/files` opens the files of the selected session's machine at the
session's first workspace, and `/files <path>` at that path: an absolute
one, one under the home (`~/…`), or one relative to the workspace. Without
a workspace it opens the first machine that lists its files, at its home.
The listing is on the left, folders first; on the right a preview of the
highlighted file shows the first 64 KiB of a text file, highlighted, and
for any other file its kind and size, which the web page shows in full
(`o`). The title names the place and the folder.

| Key | Action |
|---|---|
| Up, Down, Page Up, Page Down, Home, End | Move through the listing |
| Enter or Right | Open a folder; on a file, move the arrows to its preview (Esc returns) |
| Backspace or Left | The folder above |
| `/` | Filter the listing by name as you type (Enter keeps it, Esc clears it) |
| `.` | Show or hide names that start with `.` |
| `m` | Browse another place: the session's workspaces, then each machine (or each runtime of a machine whose runtimes see different files) |
| `g` or Ctrl+L | Type a folder to go to |
| `y` | Copy the highlighted path, or the folder's |
| `i` | Insert the highlighted path into the composer and close the panel |
| `o` | Open the file, or the folder, in the web page's Files view (needs `[server] page_url`) |
| `r` | List the folder again |
| Esc | Close the panel |

On a daemon of client protocol 1.115 or later, the panel also changes
files. An action acts on the rows `Space` marked (`*` before the name), or
on the highlighted row:

| Key | Action |
|---|---|
| `Space` | Mark or unmark the highlighted row, and move down |
| `e` | Edit the highlighted text file (up to 8 MiB) in `$VISUAL` or `$EDITOR`; it is saved when the editor exits with changes, only if the file still holds what was opened. If it changed meanwhile, the last line asks: `r` reload (drops yours), `o` overwrite, `k` keep your text in a file on this computer, whose path it shows |
| `R` | Rename the highlighted row, on the last line |
| `n` / `N` | Make a folder (and open it) or an empty file, named on the last line |
| `D` or Delete | Delete for good, after a confirm that names what goes: `y` deletes, anything else keeps |
| `c` / `x` | Copy or cut the rows; the last line shows what is held |
| `p` | Paste into the folder shown, which may be on another place (`m`): a copy, or for a cut a move whose sources go only once each copy is complete and checked |
| `U` | Upload a file or folder of this computer, typed on the last line, into the folder shown. A folder is read in the background, the last line counting its files; one of more than 10,000 files or 1 GiB asks first: `y` uploads it all, anything else keeps it |

Copies, moves, and uploads run in the daemon, and the last line shows the
newest with its progress. When an item's name is taken it asks there:
`r` replace (merge, for a folder), `k` keep both (`name (2)`), `s` skip,
or `R`, `K`, `S` for every later one.

A click selects a row and a second click opens it; the wheel moves through
the listing, or scrolls the preview under it. The path a file tool's
title row names (a read, a write, an edit) is a link: a click opens
`/files` at the file, on the runtime the call ran on.

In the [runtimes panel](#runtimes-panel)'s Attach form, Ctrl+O on the
workspace path opens the same listing as a folder picker when the runtime
can list its folders (the field's label says so). It starts at the path in
the field, or at the nearest folder above it that exists, or at the home,
and lists folders only, marking those that hold `.git` or `AGENTS.md`. Its
first row, `. (use this folder)`, chooses the folder shown; Enter on any
other row opens that folder, and `u` chooses the highlighted folder without
opening it. `n` asks for a new folder's name on the bottom line, makes it
in the folder shown, and opens it. The field gets the folder in its `~/…`
form; Esc returns to the field unchanged.

A daemon older than client protocol 1.112 does not list files: `/files`
says so.

## Background calls

A running call of a tool that supports the background (such as `bash` or
`delegate_subagent`) shows
a `[background]` button at the right end of its title row. Clicking it moves
the call to the background once the tool can be detached: the call's row ends
with the result the model got (`User manually moved this call to the
background …`) and `· background`, and the run goes on while the call keeps
running. The model can also start a call in the background itself.

While the selected session has background calls, a bar above the composer
lists them; clicking it, or `/background`, opens a panel with one row per call
(job, tool, its argument, how long it has run, and who moved it). Up/Down
select a row, `s` or a row's `[stop]` stops that call, and Esc closes the
panel. A stopped call still reports to the model, as stopped by you. An ACP
agent's own command, which only the agent can stop, has `[forget]` in place
of `[stop]`: `s` or a click takes it off the list without stopping it, for a
command the agent lost track of. A
subagent working on its own, outside a call that waits for it, is listed under
its handle; stopping it cancels the turn it is running, and the subagent
reports that turn as cancelled. Cancelling the session's run (Esc) never stops
its subagents. See
[Background calls](../reference/tools.md#background-calls) for what the model
sees.

An [ACP agent](../extend/acp-agents.md)'s own command that keeps running after
its call ended (such as Claude Code's background shell) is listed in the bar
too, without a stop. When it ends, the transcript shows a row where the end
arrived, `◇ ▸ Background: <command> ended`; opening it shows the agent's tool,
how long the command ran in the background, its exit code when the agent says
it, and the whole command. When the end wakes the agent, the row comes before
the agent's own run, which still says only that the agent woke on its own.
Until then, or for up to 90 seconds, the row starts `Background (settling):`:
the agent may yet follow up, and an idle restart waits for it.

## Approvals

An approval docks above the status bar in place of the composer, leaving the
conversation visible above it. A session shows its subagents' approvals and
questions as well as its own, at any depth, so the root shows the whole
tree's; one from a subagent names it in the top border. It shows the call it gates the way you need to
judge it: its icon and title, its argument blocks (such as a command), and its
preview (such as an edit's or write's diff as of preparing the call), drawn as
the transcript draws them; a call that describes neither shows the request's
resources. Below that, `why` says what asked (your permission
rule and its source, or the model's own reason), `reviewer` gives the approval
reviewer's reason for passing the call to you ("The reviewer asks: …", or that
its review failed), and a last row says what the focused decision does. A
call the reviewer allowed or denied without you names its reason in its info
row. A countdown appears in the top border when the request
expires (the window opens when the call reaches you), and `d` (or clicking `details`) expands the full prepared-operation
identity: ids, fingerprints, and the policy trace.

The decisions follow the request's constraints: allow once, allow for the
session tree, reject, or cancel. Left/Right or Tab move focus between them and
Enter answers with the focused one; each button also names its own key: `y`
allows once, `a` allows for the session tree, `n` rejects, and Esc cancels when
the request is cancellable. Letter keys are case-insensitive and do nothing for
a decision the request does not offer. Clicking a button answers with it.

`e` opens a note for a rejection: type why, or what the agent should do
instead, and press Enter to reject with it; the agent receives the note with
the refusal. Esc closes the note without answering, and an empty note sends a
plain rejection. Long panels scroll with arrows, Page Up/Page Down, Home, and
End, or the mouse wheel.

While an approval is on top it owns the keyboard: other typing and pastes are
dropped rather than landing in the hidden composer (a paste goes into an open
note), and Ctrl-C still cancels the run. Enter, the letter keys, and `e` ignore
presses for 400 ms after a request appears, so keystrokes already on their way
to the composer cannot answer it; the panel says so beside its buttons, and a
second press once it has settled goes through.

The permission mode appears in the bottom bar, `⚠ yolo` in the warning colour.
Click it, or run `/mode`, to choose one from a list above the bar that says
what each does: `auto-approve`, `auto-approve-n`, `auto-approve-y`, `ask`, and
`yolo`, the current one ticked. Up/Down and Enter, a row's number, or a click
choose; Esc or a click beside the list closes it. In `/permissions`, `m` or a
click on the panel's mode opens the same list, which goes back to the panel.
An ACP agent's own modes still cycle with a click. The mode applies to
subsequent approvals throughout the selected session tree, including delegated
descendants. While a new-session draft is open, the mode shown and chosen is the
draft's own, applied when its first prompt creates the session; it starts as
the daemon's [`[approval] default_mode`](../engine/approval.md). Hard policy denies and doom-loop rejection still win in every
mode. See [Permissions](../extend/agents.md#permissions).

When pricing is available, the bottom bar also shows the selected session's
estimated cost between the permission mode and context usage. Click the cost to
open the `/usage` dashboard. Unpriced sessions omit the segment.

While a [cron job](#scheduled-prompts) fires into the session on screen, the bottom bar
shows `◷` and the time to its next fire after the permission mode (`◷ 12m`,
`◷ 3h · 2` for two jobs, `◷ queued` while a fire waits for the running
turn); it is the first to give way when the bar is narrow. `/cron` and
`/webhooks` list the session on screen's own jobs and webhooks first: those
that fire or deliver into it, those an agent made in it, and the one that
started it.

The left of the bottom bar shows the session's project while no run is
active (see [Projects](#projects)), then the runtimes the selected session,
or a new session before its first prompt, attaches besides `global`. With one, it
shows the runtime and its workspace, for example `labpc · ~/api`; with
several, their attachment names, for example `local_web, labpc_api`. It
shows `global` when that is all the session attaches, and `no runtimes` for
a session with none.

## Questions

An [ACP agent's question](../extend/acp-agents.md#questions-from-the-agent)
docks in the same place, titled `<agent> asks · waiting on you`, while no
approval is on top. A form lists its fields: radios for a choice, boxes for
a multiple choice and for yes or no, and a line for text and numbers, each
with its title, what it takes (`required`, bounds, a format), and its
description. Tab and Shift-Tab move between the fields and the buttons, the
arrows between a field's choices (past the last, on to the next field),
Space picks a choice or flips a box, and Enter picks and moves on, or
presses the focused button. **Submit** checks the form and, when a field
does not fit, names it under the field and moves there; **Decline** and
**Cancel** (Esc) answer at once. A page to open shows its host, the whole
URL, and any warning; focus starts on **Copy link** (`c`), and **Done**
answers once you have finished there. The panel owns the keyboard and
pastes (a paste goes into the focused text field), the wheel scrolls it
when it is long, Ctrl-C cancels the run, and the answers wait out the same
400 ms as an approval's.

## Notifications on other devices

The daemon can push a notification to a phone or a browser when a session
finishes its turn or an approval waits (turn them on in the web client; see
[Notifications](web.md#notifications)). It pushes nothing for the session
the TUI shows while its terminal has focus and you used it in the last two
minutes. The TUI asks the terminal to report focus; in a terminal that does
not (or inside a multiplexer that does not pass it on), the TUI never says
you are there, so the push still comes.

## Runtimes panel

`/runtime` (titled *Attached runtimes*) lists the selected session's
[runtime attachments](../specs/runtimes.md#5-session-attachments): each
attachment's name, runtime and capability (`labpc/coding`), workspace, and
instance status (`starting`, `ready`, `reconnecting`, `failed`, `stopped`, or
`not running`), and the MCP servers its instance hosts counted by state
(`MCP 1 connected, 1 failed`). The details pane shows the selected
attachment's kind, what its capability offers (the runtime's description of
it), platform, for a failed instance the reason, and each MCP server the
instance hosts with its state, tool count, and why it failed or what it
waits for (from `mcp.server.list`), its runtime's runtime-scoped servers
among them marked `runtime-wide`. The machines view counts each runtime's
MCP servers the same way and lists them in the selected runtime's details,
including, before any workspace of it is open, its runtime-scoped servers
and its workspace-scoped ones as `starts with a workspace`. Under each
server the details list its tools by the server's own names (`tools:`) and
those its filters left out (`left out:`), then the ACP agents the runtime
offers, each available or not, with the templates over it. The details
grow with them, up to half the panel. On a runtime, `s` opens `/mcp` with
that runtime's servers only, where `n` adds one to it, and `a` opens its
ACP agents: `n` declares one (its ID, command as a JSON array, environment,
description, and whether it is enabled), `e` edits the selected one (a new
ID renames it, and its document when no other runtime declares the old ID),
space enables or disables it, `d` removes it (its documents stay), `o`
opens its document in the editor (a new one from a template when it has
none), `t` writes a template over it (`acp.agent`), and Esc returns to the
machines. Every change is written to the runtime's `[runtimes.<id>]` table
in the daemon's `config.toml`, and a connected runtime takes it at once; a
runtime that is not connected is edited the same way, and its details say
its changes apply when it connects. On a runtime the daemon starts from a
template, `c` connects it now, to try that it starts (`runtime.connect`),
and `d` disconnects it (`runtime.disconnect`) until a session, run, or
delegation needs it again; opening a session does not start it. While a
run of a session that attaches the runtime or a background call on it is
going on, the action bar says so in place of `d`. The panel refreshes on
every runtime change and while it is open.

Press `a` to attach: the panel lists every capability of every runtime
(`labpc/coding`, `devbox/computer_use`), with its description and whether
the runtime is connected; the details below the list repeat the selected
capability's description. Type to filter by runtime, capability, kind, or
description, choose with the arrow keys, and press Enter. A capability that
takes no workspace attaches at once; one that takes a workspace asks for its
path next (Enter attaches, Ctrl+O chooses a folder in a
[folder picker](#files) when the runtime lists its folders, Esc returns to
the list). A runtime that has not
connected yet is one entry: attaching it connects it and takes its only
capability, its workspace is optional, and the details show why its last
connection failed. The path is passed to the runtime as typed and resolved on its
machine (see [Runtimes](../runtimes/index.md)). Press `d` to detach the selected
attachment, and `r` to retry its instance now, for example after fixing why it
failed (`runtime.reconnect`). The daemon refuses both
while the session has an active run, and refuses attaching an instance the
session already has; the refusal appears in the status line. Attaching starts
the instance first and records nothing when it fails to start.

Before a new session's first prompt (at startup, or after `/new`), the panel
edits the runtimes that session will attach, starting from the defaults: `global`, and the `coding` capability at
the TUI's directory (`local`'s, or this machine's when the daemon is remote).
Each instance opens as soon as it joins the list, so its status and any
failure show before the session exists, and an instance the list already
holds is refused. `a`, `d`, and `r` edit the list and contact no session;
the first prompt creates the session with exactly the listed runtimes, and
fails without a session when one of them cannot start.

When an MCP server or runtime instance a session uses fails to connect, or
drops and does not reconnect, the TUI adds an error row to each affected
session naming the server or runtime and the reason (see
[MCP connection lifecycle](../extend/mcp.md#connection-lifecycle)).

**Tool groups.** The details of a session's attachment end with its
[tool groups](../sessions/index.md#tool-groups-and-skills) (`global`'s
row has the daemon's own groups and top-level MCP servers): each one's state
(`on`, `deferred`, `off`), who set it (the defaults, the agent, the project,
or this session), tool count, and token estimate. Tab moves the keys to
them: ↑↓ pick a group (its tools show under it), ←→ step it through on,
deferred, and off, and `d` resets it to what the layers below give; Tab or
Esc moves the keys back to the attachments. A group the permissions hide
says so; `/permissions` decides it.

## Usage dashboard

`/usage` opens a read-only view with the selected session first and its complete
delegation tree second. The tree count includes the selected session, and
the tree's heading says what its files take on disk. Each
section shows request count, input, output, and reasoning tokens, cache reads
and writes, cache hit percentage, estimated cost when configured, and a
per-model breakdown. Models are sorted by descending estimated cost, with
unpriced models last; ties use input tokens and then model name. Token counts
use thousands separators, hit rates use one decimal place, and costs use the
same formatting as the bottom bar. `unpriced` means the active configuration
does not provide all rates needed for the observed token categories, while
`n/a` means a hit rate cannot be computed.

Use Up/Down, Page Up/Page Down, or the mouse wheel to scroll when needed, and
Esc to close. Clicking the selected session cost in the bottom bar still opens
this panel.

See [Usage and cost](../sessions/usage.md) for recording and pricing semantics.
