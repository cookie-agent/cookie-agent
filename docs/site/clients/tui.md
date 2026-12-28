# Terminal UI

The terminal UI is cookie's default client. The [web client](web.md) works
with the same daemon from a browser, the [command line](cli.md) runs a
prompt without a UI, and [Persistent daemon](../daemon/persistent.md) covers
running the daemon apart from the TUI.

## Starting the TUI

Start in the workspace where the agent should operate:

```sh
cookie
```

When a daemon already runs on this machine, `cookie` opens the terminal
client on it (see [A daemon already running](../daemon/persistent.md#a-daemon-already-running));
otherwise it starts the engine and the terminal client together in one
process. When at least one model is available, select an agent and model if
needed, type a request in the composer, and press Enter. A new session
starts on the daemon's [default agent](../extend/agents.md#the-default-agent).

With no session open, the conversation pane lists the sessions that wait for
you (`✋`, with what they wait for), then the ones used last, each with its
agent, directory, and when it was last active. Click one, or use Up/Down and
Enter in the empty composer, to open it. While a session's history is on its
way, the pane says `Loading conversation…` with its progress.

Useful first commands, from the [command palette](#command-palette), are
`/sessions`, `/new`, `/model`, `/compact`, and `/cancel`.
[Agent](../extend/agents.md) covers authored prompts and permissions, and
[tui.toml](../tui/configuration.md) the TUI's own settings: its theme, the
diagnostic filter, and the transcript mode.

Every clickable element highlights under the mouse pointer; text fields, such
as the composer and picker searches, show their caret instead.

## The screen

- **The bottom bar** starts with where the engine runs: the daemon's
  address, or `standalone`. While no run is active it then shows the
  session's [project](#projects), followed by the runtimes the session (or a
  new session's draft) attaches besides `global`: one as its runtime and
  workspace (`labpc · ~/api`), several by their attachment names, `global`
  when that is all, and `no runtimes` for none. With no session open and no
  draft, it says `no workspace`. Its right end shows:
  - `✋ 2` while other sessions wait for you; click it to open the one that
    waited last;
  - the [permission mode](#permission-mode);
  - `◷ 12m` while a [cron job](#scheduled-prompts) fires into the session
    on screen, with the time to its next fire (`◷ queued` while a fire
    waits for the running turn);
  - `⇄ 2` while [forwards](#forwards) are active;
  - the session's estimated cost, when it is priced; click it for the
    [usage dashboard](#usage-dashboard);
  - the prompt cache: `🔥 41m` while warm, `❄ cache expired` after (see
    [before the cache expires](../sessions/compaction.md#before-the-cache-expires));
  - the context's size, `over window` once it is larger than the model's
    window.

  On a narrow terminal the cron badge, the cost, and the cache give way
  first.
- **The session sidebar.** On a terminal at least 140 columns wide, a
  sidebar at the left lists the pinned sessions, those waiting for you, then
  the recent ones, marked `✋` (waits for you), `⏳` (runs), or `●` (unread).
  Click a row or press Alt+↑/↓ to switch, and Ctrl+B to hide or show it.
  Under a session whose subagents wait for you or run, a line counts them
  (`▸ ✋ 1 · ⠋ 4`): a click lists them below, each a click away, or hides
  them again; with one subagent waiting, `✋` opens it.
- **Find.** Ctrl+F opens a find bar in the composer's place: it counts where
  your text shows in the conversation (ignoring case; folded rows are not
  searched), Enter or ↓ scrolls to the next hit and Shift+Enter or ↑ to the
  previous. Esc closes it.
- **The status line** is the right end of the composer's bottom border. A
  message there, such as why a key did nothing, shows for a few seconds and
  dims out. An error shows in red and stays until you press a key or click.
  `/messages` lists the last hundred status messages with their times, so a
  long or vanished one can be read in full.
- **Disconnected.** While the daemon is unreachable, a banner on the top row
  says so, with the try and how long the connection has been down, and a
  **Retry now** button. The conversation under it is dimmed, since it may be
  out of date.
- **Narrow terminals.** Below 100 columns the TUI draws a compact profile:
  overlays take the full width, the session picker takes every row, and
  actions shrink to their keys (`^R rename`, `^D delete`). A tool's long
  lines are cut at the right edge with `…`; a click on a cut line shows the
  call's lines whole. Below 30 rows the approval panel drops its blank
  rows.

## Composer

Enter sends the composer, and Alt-Enter queues it (see
[Steering, queueing, and the pending strip](#steering-queueing-and-the-pending-strip)).
Ctrl-J inserts a newline in any terminal. Shift-Enter and Ctrl-Enter do too
where the terminal tells them from Enter: one that speaks the kitty keyboard
protocol (kitty, WezTerm, foot, Ghostty, recent iTerm2 and Alacritty), and
the Windows console. Elsewhere, such as macOS Terminal or tmux without
extended keys, they arrive as Enter and send the draft, so the empty
composer's placeholder ends in `ctrl+j newline`.

- Arrow keys move by character or visual line; Ctrl-Left and Ctrl-Right by
  word. Ctrl-Backspace and Ctrl-Delete remove a word. Home and End move
  within a line, and Ctrl-Home and Ctrl-End to the start or end of the
  draft (Ctrl-End at the draft's end jumps the conversation to its bottom).
- Tab and Shift-Tab cycle the draft agent; Ctrl-T cycles the draft model's
  variants, like clicking the bracketed variant in the composer title. In
  an existing session the picks are shared with every client (see
  [Selections are shared](../concepts/clients.md#many-clients-at-once)).
- Ctrl-A selects the whole draft; typing or pasting over a selection
  replaces it. Ctrl-Z takes back the last bulk edit (typing over a
  selection, a paste, a cut, or a word delete).
- On Unix, Ctrl+Z with nothing to undo suspends the TUI to the shell, and
  `fg` brings it back.

The composer keeps keyboard focus while you click around the conversation;
only a panel, the command palette, or an approval takes it away. Each
session keeps its own draft, text and attached files, until the TUI exits.

The agent and model panels search as you type: agents by ID and
description, models by display name and `provider/model_id`. Down, Tab, or
Enter moves into the matching rows. The agent panel lists the agents that
cannot run now last, dimmed, marked `✗`, and with why (no model; no
connected machine offering an ACP agent; a missing inherited document); an
agent you turned off is not listed.

After a fallback model succeeds, the session goes on from that model and
the ones after it in the chain; pick an earlier model in `/model` to go
back to it.

### Attachments

`/attach` asks for the path of a file and attaches it to the next message
(see [Attaching media](../sessions/media.md) for what each model gets and
the label it sees for the rest). Pasting text that is exactly the path of
one existing file, as a terminal pastes a file dropped on it, asks whether
to attach that file; Cancel pastes the path as text instead. The TUI
uploads the file to the daemon, so the path only needs to exist where the
TUI runs. Only a file over the daemon's 25 MB upload limit is refused, and
the TUI does not shrink images.

Each attachment shows on the composer's bottom border as
`📎 name · type · size`, followed by ` · linked` when the model sees only
its label but `read_artifact` or `transfer` can get at it, or
` · can't read` when nothing the model has can; the status line gives the
reason. While a file goes up its chip reads `⇡ name · uploading ▰▰▱▱▱ 42%`,
and Enter waits until every upload has finished. Backspace at the start of
the draft removes the newest chip, or cancels its upload. A message may be
attachments alone, and a message taken back returns its attachments with
its text.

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
palette. Its own search field filters the commands and never touches the
composer. Up and Down move, Enter chooses, and Esc closes. With an empty
search the list starts with the commands you used recently, then the common
ones; `/quit` is always last, so Ctrl-P then Enter never quits. Rows whose
command also has a key show it at the right. Aliases, listed below, match
the search but are not shown.

Commands that need input ask for it in a follow-up step; `/rename` alone
takes its title after it in the search. Esc in a step returns to the
command list.

| Command | Action |
|---|---|
| `/new` | Choose the next root-run agent |
| `/preset` | Select the preset for the next root run and future new sessions; see [Agent presets](../extend/agents.md#agent-presets) |
| `/agent` | Choose the agent for the next run |
| `/agents` | Customize, open, turn off, reset, or replace agent documents; see [Agent documents](#agent-documents) |
| `/model` | Choose the model for the next run, then its variant; for an [ACP agent](../extend/acp-agents.md), the values of its model option. Each row shows, dimmed, the ID an agent document's `models` writes for it |
| `/options` | Change the options of the session's ACP agent, such as its model, mode, and effort; listed while the agent offers options |
| `/connect` | Connect or update a managed provider; Enter on a connected one lists its models, where `R` signs in again and `D` disconnects |
| `/mcp` | Manage MCP servers; see [MCP servers](../extend/mcp.md) |
| `/runtime` (also `runtimes`) | Attach and detach the selected session's runtimes, or choose a new session's; see [Runtimes panel](#runtimes-panel) |
| `/files [path]` (also `browse`, `ls`) | Browse the files of the selected session's machine; see [Files](#files) |
| `/background` (also `bg`) | List and stop the selected session's background calls; see [Background calls](#background-calls) |
| `/queue` (also `pending`) | List everything that waits for the selected session's model; see [the pending strip](#steering-queueing-and-the-pending-strip) |
| `/config` | Edit the daemon's `config.toml` and agent documents in your editor, create and delete agents, reload hand edits (`r`), and restart the daemon (`R`); see [config.toml](../engine/configuration.md#changes-while-the-daemon-runs) |
| `/restart` | Restart the daemon, when idle or now; see [Restarting the daemon](#restarting-the-daemon) |
| `/onboard` | Set up Cookie; see [Setting up](#setting-up) |
| `/memory` (also `memories`) | Browse, edit, create, and delete the daemon's memories; see [Memory](../sessions/memory.md#managing-memory) |
| `/cron` (also `crons`) | Manage the daemon's cron jobs; see [Scheduled prompts](#scheduled-prompts) |
| `/cron new` | Schedule a prompt in the session on screen; listed only while a session is open |
| `/webhooks` (also `webhook`, `hooks`) | Manage the daemon's webhooks; see [Webhooks](#webhooks) |
| `/webhooks new` | Make a webhook that delivers into the session on screen; listed only while a session is open |
| `/forwards` (also `forward`) | Manage the daemon's forwards; see [Forwards](#forwards) |
| `/plugins` (also `plugin`) | Show each plugin's status, tools, hooks, and last failure, and restart one with `r`; see [Plugins](../extend/plugins.md#status-and-restarts) |
| `/mode` | Choose the permission mode; see [Permission mode](#permission-mode) |
| `/permissions` (also `perms`) | Edit session permission overrides; see [Permissions](../extend/agents.md#permissions) |
| `/sessions` (also `resume`, `load`, `continue`) | Choose, rename, or delete a session; see [Session picker](#session-picker) |
| `/project` (also `projects`) | Choose the project of the selected session, or of a new one; see [Projects](#projects) |
| `/share` | Make a [guest link](../sessions/sharing.md#sharing-a-conversation) to the selected session and show its address: `/share <who it is for>` names it. Revoke it with `cookie share revoke` or in the web client |
| `/rename` (also `title`) | Rename the selected session; see [Renaming](#renaming) |
| `/skills` | Search user-invocable skills, pick one, then enter optional arguments; space switches the highlighted skill on or off for the agent; see [Skills](../extend/skills.md) |
| `/attach` (also `file`, `image`) | Attach a file to the next message; see [Attachments](#attachments) |
| `/usage` | Show the session's and its tree's usage; see [Usage dashboard](#usage-dashboard) |
| `/copy-id` (also `id`, `uuid`, `session-id`) | Copy the session's ID, which other sessions and the CLI reach it by |
| `/about` (also `version`, `licenses`, `notices`) | Show this TUI's version and client protocol, cookie's license, and the third-party notices |
| `/messages` (also `errors`, `status`, `log`) | Show the last hundred status-line messages |
| `/cancel` | Cancel the active run |
| `/goal` | Set the root session's goal; see [Goal bar and details](#goal-bar-and-details) |
| `/compact` | Prompt for an optional focus, then compact the selected idle session |
| `/events` | Pick the diagnostic event filter for this TUI; see [`minimum_event_level`](../tui/configuration.md#minimum_event_level) |
| `/transcript reduced`, `/transcript full` | Fold each reply's work into one row, or show all of it; see [Transcript details](#transcript-details) |
| `/agent-panel show`, `/agent-panel hide`, `/agent-panel auto` | Pin the [subagents panel](#subagents-panel) shown or hidden for the current root session, or let it follow delegated agents (the default) |
| `/keys` (also `help`) | Show the key reference; see [Keys](#keys) |
| `/quit` (also `q`, `exit`) | Exit the TUI |

In a read-only session owned by another cookie process, the commands that
write to the session are hidden.

In a session of an [ACP agent](../extend/acp-agents.md), the palette also
lists the slash commands the agent offers, marked `(agent)`. Choosing one
that takes input asks for it, then sends `/<name> <input>` to the agent.
The agent picker lists the agents runtimes offer with where the session
would run them (`claude [on local]`); one that cannot run there is dimmed
with why (`[needs lab attached]`). The agent's plan shows in the transcript
as a checklist (`[x]` done, `[~]` in progress, `[ ]` pending), its own tool
calls name it, and its notices show as `Notice` blocks.

The composer only ever sends messages: text beginning with `/` is sent as a
prompt like any other. To start a message with `/`, open the palette and type
`/` in its empty search; the palette closes and a literal `/` lands in the
composer.

## Goal bar and details

`/goal` in a root session sets a [goal](../sessions/goals.md). The bar
above the composer shows its state, elapsed time, and how many requirements
are met; for a blocked goal, what input is needed.

Click the bar to open Goal details, or press **F6** to focus the bar, **Tab**
to move between details and the controls, and **Enter** to select one:
**Pause**, **Resume**, or **Cancel**, as the goal's state allows. Details
show the full objective, any blocker or completion evidence, and the
requirements: `[ ]` pending, `[~]` in progress, `[x]` met. **Enter** or
**Esc** closes them. A completed or cancelled goal leaves the bar; **F6**
reopens its details.

## Restarting the daemon

While the daemon's configuration lists parts that apply only after a
restart, a banner above the conversation says so, such as
`⟳ Restart needed to apply: plugins, runtimes`, with a *Restart daemon*
button. The button, `/restart`, and `R` in `/config` open the same
confirmation: **Restart when idle** (Enter or `i`, the default), **Restart
now** (`n`), which says how many turns it interrupts, or **Cancel** (Esc).
The banner then says what the restart waits for, and once the connection
closes the TUI reconnects. A daemon not started by `cookie daemon`,
including the engine of `cookie --standalone`, cannot restart itself and
says so. See
[Restarting the daemon](../daemon/persistent.md#restarting-the-daemon).

## Agent documents

`/agents` lists the official agents, the ACP agents, the templates, and your
own agents, each with where its document comes from (`official 1.2.0`,
`customized`, `replaced`, or `follows _acp`) and `cannot run` when the
daemon says so; the lower pane says why, and which actions the selected
agent offers:

- Enter **customizes** an official or ACP agent: the daemon writes a
  document of yours that inherits it, with the inherited keys as comments,
  and the TUI opens it in your editor. On an agent you have a document of,
  Enter opens it.
- `d` turns the agent off or on.
- `x` **resets** it, deleting your document.
- `R` **replaces** it with a copy of the official document, which refreshes
  no longer change.

`x` and `R` ask once more. See
[Inheriting an agent](../extend/agents.md#inheriting-an-agent).

## Subagents panel

While delegated agents run, a panel shows the session's delegation tree.
`/agent-panel show` and `/agent-panel hide` pin it for the current root
session, and `/agent-panel auto` lets it follow delegated agents again: it
shows while a subagent runs or waits on a background call or another
subagent.

Siblings in the tree are ordered as the [session picker](#session-picker)
orders sessions, each branch kept together, and each row has the same marks
(`⏰` in place of `⏳` while a subagent waits). The running ones come first;
the idle and archived ones fold behind one line, `3 idle · 2 archived ·
show`, which a click lists or (`hide`) folds again. The subagent you are
viewing always shows.

## Setting up

When the TUI connects to a daemon that is not set up (see
[Set up](../quickstart.md#set-up-model-providers-an-acp-agent-or-both)), a
notice above the composer says what is left, with **Set up** and **Not
now**. Not now hides the notice on this machine until what the daemon
misses changes. `/onboard` opens the panel any time. Finishing in any client
hides the notice here too.

The panel shows its steps as tabs, each done one with a check; ← and →
(or Tab) move between them, and a tab can be clicked:

1. **How agents run**: `1` toggles **model providers**, `2` **an ACP
   agent**.
2. **Provider**: the connected providers; Enter opens `/connect`.
3. **Default model**, 4. **Small model**, and 5. **Utility model**: Enter
   opens the model list, then the model's variants.
6. **ACP agent**: `p` moves through the daemon's presets and **Another ACP
   agent**, `e` edits its ID, command, environment, and whether it
   [searches its own tools](../extend/acp-agents.md#tools-on-demand) (Tab
   moves between them, Space toggles the last, Esc or Enter stops), and `w`
   switches between every machine and this daemon's machine only. Enter
   declares the agent, and `c` checks it on each runtime that offers it.
7. **Tools**: a number adds or drops an MCP preset; `r` picks the runtime
   that runs them, and `g` the agent new sessions start with.
8. **URL**: where you open Cookie from, so its links work there. `1` is
   only this computer, `2` your other devices too, and `3` other people too.
   `e` edits the URLs (Tab moves between them, Esc or Enter stops), and
   `c` has the daemon check that they reach it. With `3`, `s` switches
   between a separate URL for links, on a
   [public port](../daemon/remote-access.md#public-share-links), and the
   page's, and `t` between the lines for cloudflared and Tailscale Funnel.
   ↑, ↓, and the wheel scroll a step longer than the panel.

`f` (or **finish**) sets everything up, or says what is missing. The summary
lists the settings written and offers a first session. `n` is Not now, and
Esc closes the panel.

## Steering, queueing, and the pending strip

While a run is active, **Enter steers** a message into it and **Alt-Enter
queues** it for a run of its own; on an idle session both start a run. See
[Many clients at once](../concepts/clients.md#many-clients-at-once) for how
the two differ.

The `Pending` strip above the composer lists everything that came in for
the session and has not reached its model yet, in the order the model will
get it (see [Held sessions](../sessions/held.md#while-it-is-held)). Every
client shows the same rows, each with a mark:

- `⏳` your steered messages and `⏭` your queued ones. A message another
  client sent is labelled with that client, such as `· tui-0192f3`. Click
  the row to take the message back into your composer, another client's
  too, or press Up in an empty composer to take back your newest one. A
  queued message of yours has **send now**, which steers it into the
  running turn.
- What producers sent: `↻` the restart notice, `↩` a subagent's report, `⚙` a
  background call's result, `✉` another agent's mail, `⏰` a cron job's
  prompt, `⚡` a webhook's event, `◎` a goal reminder, and a plugin's or a
  runtime's message with its source. Click the row to read it in a panel.
  Only the restart notice can be dismissed, with **dismiss** at the end of
  its row.
- A row whose run a retry's backoff delays says when it starts
  (`· starts in 2m`).

The strip shows up to three rows; with more it shows two and `+N more`.
Click `+N more`, or type `/queue`, for a panel listing every item: Up and
Down choose one, Enter takes your message back or opens a producer's
message, `s` steers a queued message of yours in now, and `d` dismisses the
restart notice.

When a run fails or is cancelled, your unsent messages come back into your
composer. While a session is [held](../sessions/held.md), a banner above
the strip says why, such as `Held — stopped by you` or `↻ Interrupted by a
daemon restart`; click its **resume**, or press Enter in an empty composer,
to resume it. When the session's agent was deleted, the banner names it and
**pick agent** (or Enter) opens the agent picker instead; a subagent's
banner has no button, since only its agent coming back lets it go on.

## Selection and clipboard

Drag in the conversation or composer to select text. Dragging above or below
the conversation scrolls it while the button is held. Ctrl-C copies the
selected text and clears the selection; Ctrl-X cuts only a composer
selection. With no selection, Ctrl-C cancels the active run, stopping its
tool calls at once (see
[Cancelling a run](../reference/tools.md#cancelling-a-run)); when there is
nothing to interrupt, pressing it twice within two seconds quits. Pressing
Esc twice within two seconds also stops the active run or compaction: the
first press says so in the status line. Esc clears a selection first.

Conversation copy removes role gutters, borders, and code-fence chrome, so code
is copied as raw source. A line the pane wrapped copies as the one line it was.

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

Pinned sessions come first. **Attention** comes next: active sessions
(running, held, or waiting on a background call or a subagent) and finished
sessions still unread, newest first by your last message or the parent
agent's. **History** holds the rest, newest first by last activity. A
finished unread session you open keeps its Attention place until you leave
it.

After its title a row shows `✋` while an approval or a question waits for
you in the session or one of its subagents, else `⏳` while a run goes, `⏸`
while it is held, `↻` when a daemon restart interrupted it, and `⏰` while
something will start its next run. A session with subagents says how many,
and how many run (`3 subagents, 1 running`). A session a
[cron job](#scheduled-prompts) started leads with 🕒, one a webhook started
with ⚡, and an unread one with `●`: it finished, or waits on you, while
nobody was there to see it. Viewing it in a focused terminal you used in
the last 2 minutes reads it, in every client.

- The picker lists the sessions active in the last 30 days, and every
  pinned, unread, or busy one whatever its age. **Ctrl+O**, or the **Older**
  button, adds a month at a time.
- **Ctrl+A**, or **All directories**, lists every directory's sessions
  instead, each row naming its directory; press it again (**This
  directory**) to go back.
- **Ctrl+P**, or the project button, filters by project: all projects, then
  each project, then the sessions in no project.
- **Ctrl+K**, or **Mark read** / **Mark unread**, marks the highlighted
  session.
- **Ctrl+T**, or **Pin** / **Unpin**, pins it. Pinned sessions show 📌 and
  are listed whatever their age; a pin shows in every client.
- **Ctrl+X**, or **Archive**, archives the highlighted session with its whole
  tree; the daemon refuses while anything in the tree is at work. **Ctrl+G**,
  or **Archived**, lists the archived sessions instead, where **Ctrl+X**
  (**Unarchive**) brings one back.
- **Ctrl+R**, or **Rename**, renames it; see [Renaming](#renaming).
- **Ctrl+D**, **Delete** while the list has focus, or the **Delete** button
  asks to delete the highlighted session, naming it and how many subagent
  sessions go with it; **y** or Enter deletes it, and **n** or Esc keeps it.
  Deleting cannot be undone; when the daemon refuses, the status line says
  why. See [Delete](../sessions/index.md#delete).

### Archived sessions

Opening an archived session, from the picker, the sidebar, the subagents
panel, or a link, shows its **Archived page** in place of the conversation
and the composer: its title, agent, when it was archived, and its final
result. Its one action is **Unarchive** (Enter, `u`, or the button), after
which the session opens as any other.

## Renaming

- `/rename Fix the parser` sets the selected session's title.
- `/rename --auto` goes back to the [automatic title](../engine/sessions.md#session_title).
- `/rename` alone, and **Ctrl+R** in the session picker, open a field
  holding the current title. Enter saves it; Enter on an emptied field goes
  back to the automatic title, and Esc keeps the title as it was.

See [Titles](../sessions/index.md#titles).

## Projects

While no run is active, the bottom bar starts with the session's
[project](../concepts/projects.md): its emoji and name, or `no project`.
Click the name, or choose `/project`, for the project picker: the projects,
**No project**, and **New project…**, which asks for a name and creates
the project.

- **An open session** moves to the project you pick, even while it runs;
  its runtimes and agent stay. A subagent belongs to its root's project, so
  select the root to move it.
- **A new session** is created in the project you pick. A project whose
  defaults name runtimes gives them to the draft, and its default agent and
  preset become the draft's; an agent that is gone leaves the usual one,
  and the status line says so.

A new session belongs to no project unless you pick one; `cookie --project
<name>` starts in one.

## Message and reply menus

Click a past `You` message to open its menu (Up/Down and Enter, Esc to
close, or `c`, `r`, and `f`):

- **Copy** writes the message text to the clipboard.
- **Revert** asks first, then removes the message and everything after it,
  and puts its text back in the composer.
- **Fork** creates and selects a session that ends just before the message,
  with its text in the composer.

A finished reply's footer shows the context it left behind and its cost
(hover it for the generation speed), and ends in `⋯`: click it for
**Copy** (the reply's markdown), **Revert** (removes everything after the
reply), and **Fork** (a session that ends with it). A compaction's divider
ends in `[revert]`, which reverts to before the compaction, `[cancel]` while
it runs, or `[retry]` after a failed one. See
[Revert](../sessions/index.md#revert) for where each cuts and when the
daemon refuses.

## Transcript details

By default the transcript is **reduced**: each reply's thinking, tool calls,
and the text written between calls fold into one row above the reply,
`▸ Working… 42s` while it works, with the latest line it wrote or thought
and the call running now under it, then `▸ Worked for 1m 23s · 7 tool
calls` (with `· 1 failed`, or `Stopped after …` when the run was stopped).
Click the row to open the work, and again to fold it; once you scroll past
an open row, it stays pinned at the top of the pane, and clicking it there
folds the work. A call waiting for your approval stays outside the fold.
Ctrl-O, `/transcript full`, and `/transcript reduced` switch to the full
transcript, which shows every thinking block and tool call, and save the
choice in [`tui.toml`](../tui/configuration.md#transcript).

- A run longer than the history a session opens with folds what is not
  loaded yet into its row (`40+ tool calls`), and opening the row reads the
  rest as you scroll to it.
- A silent reply, an agent's `<no_reply/>`, is a `🤫 ▸ No reply` row that
  opens to the agent's note; silent runs, with the messages that woke them,
  fold into one row (`▸ 3 quiet wake-ups · 2m 4s`).
- The pictures, videos, and PDFs the agent's calls returned to it are
  counted on the row and named on one line under it,
  `🖼 screenshot.png · loss.png · rollout.mp4  ↗ open`. Clicking a name opens
  that file in the web page when the TUI knows the page's address; without
  one, it opens the work at the call that returned it.
- Once a session has two or more machines, each call names the machine it
  ran on, as does its approval, and a folded row lists the machines its
  work touched.

A call that waits says on whom: `✋ waiting for your approval`, or, while
the [approval reviewer](../extend/agents.md#the-approval-reviewer) decides
it, `◐ reviewing… 4s`; the bottom bar says the same.

The conversation follows new output while it rests at the bottom. Scrolling
up stops following at once, and the title says
`↑ scrolled · ctrl+end: bottom` until you scroll back to the bottom or send a
message. When output arrives below, a `↓ new output` marker shows on the
pane's bottom edge; click it to jump to the bottom. Ctrl+End jumps there
too once the composer's cursor is at the end of the draft. Each session
keeps its place when you switch away and back.

### What the model reads

Everything the engine adds to the model's input has a collapsed row whose
body is the exact text the model reads: the system prompt (with
`next: <agent>` when the next run's agent differs; for an ACP agent, what
cookie gave its session), AGENTS.md (a row at each run whose loaded files
differ from the previous run's), a loaded skill, a compaction summary, the
memory snapshot (again whenever it changes), the parent's conversation a
subagent starts from, and plugin messages. The expanded tools row lists the
searchable [deferred tools](../reference/tools.md#deferred-tools) after
`Searchable [see full prompt]:`, and a click on `[see full prompt]` opens
every announcement since the last compaction. Under a tool call's output,
its row shows what the result sent the model beyond the tool's own output:
a [loop warning](../engine/models.md#loop_warning), each message the tool emitted,
and, once the output left the model's context, the marker the model reads
in its place. A reply an interrupt cut off says `model interrupted` and
quotes the marker later requests follow it with. Click a row to show or
hide its text; long bodies are cut with a note.

### Tool calls

A tool row's icon comes from the tool's hint (shell, file read, file edit,
fetch, search, delegation, and so on; any other tool gets the hammer),
never from its name, so a plugin or MCP tool shows the same way a built-in
one does. The header shows the call's title and its primary argument; a
file tool's path keeps the file name when cut (`…/transcript/wrap.rs`).
While a call runs, its latest progress follows the title, and a command's
output grows in its row.

Expanded, a call shows its argument blocks under a muted `arguments` label,
leaving out what the header already says, then what the call shows, drawn
by the kind of each block:

- **Diffs** name how the file changed (`created`, `modified`, `deleted`, or
  `renamed`), its path, and the lines added and removed, then each hunk with
  real file line numbers, highlighted by language.
- **Terminal output** draws the program's colours (none under `NO_COLOR`),
  stderr in the warning tone, and the exit code below. A carriage return
  redraws its line as a terminal does, so a progress bar ends as its last
  state.
- **File excerpts** and **code** show file line numbers and are highlighted
  by language; **JSON** is pretty-printed; **markdown** renders like the
  assistant's text; **tables** and **key/value** lists align their columns.
- **Media** shows a chip, `📎 name · type · size`; a **link** its label and
  address; a **session reference** a row you can click to open that session.

A call without argument blocks shows its raw arguments instead, when the
diagnostic filter is `info` or `debug` (see `/events`). Long output ends with
`… N more lines (click to expand)`. A block the tool had to cut says how
much is missing, and when it names its complete content,
`click to load the full output` reads it from the daemon.

### Text

**Math** in replies and messages, TeX between `$…$` or `\(…\)` within a line
and `$$…$$` or `\[…\]` on lines of its own, shows as Unicode (`\alpha^2 +
x_i` reads `α² + xᵢ`), and displayed math is laid out in two dimensions. A
command the TUI does not know shows as written. A `$` that opens math must
touch the formula, so prices such as `$5 and $10` stay text.

**Markdown** keeps its structure as the window wraps it: quotes keep their
bar, list items hang, and code blocks and tables stay indented. A link shows
where it goes after its text, as `text <https://…>`; a plain `https://…` URL
in the text is a link too. A click on a URL opens it in the browser. A
`<br>` breaks the line, a `<details>` block shows its summary in bold and its
text, and other HTML shows as written.

A user message longer than 12 rows shows its first 12 and
`… N more lines (click to expand)`.

### Assets

A reply's `<attach …/>` tag ([Assets and attachments](../sessions/assets.md))
shows as `📎` and the file's name in the text. Under the text, each
attachment has a line: its title, file, type, and size, then a link into
the daemon's web page, such as
`↗ http://127.0.0.1:7419/#session=<id>&asset=asset_3f9a1c2e`: click it, or
press Enter on it, to open it with the system opener, or copy it. One that
waits for you shows *Allow* and *Deny*, and one that failed says why. The
link uses the daemon's `[server] page_url` when it has one, else the address
the TUI reached the daemon at, and never carries the token. A TUI with a
daemon inside its own process has no web page: it says to open the web
client instead.

## Error details

When the daemon refuses a request, the status line shows its message and its
hint, what to do next; every refusal also has a stable code (see
[Errors](../reference/errors.md)). Technical detail, such as the upstream
cause, goes in an error row in the session you are viewing. A run that
fails adds a row with the model, provider, HTTP status, request ID, and
response body when the provider sent them.

Warning and error rows lead with 🚨 or ❌ and show only their first line,
behind a `▸`: click it for the rest. A warning or error identical to the row
before it counts on that row (`repeated 6×`) instead of adding a copy, so a
retry loop stays one row. For a failed tool, open the tool's row.
MCP connection failures show in `/mcp`.

Internal logs are off by default. Set `RUST_LOG` (for example
`RUST_LOG=debug`) to write them to stderr; since the TUI draws on the same
terminal, redirect stderr to a file: `RUST_LOG=debug cookie 2>cookie.log`.
The CLI prints the detail with `--error-details` (see
[Failure diagnostics](cli.md#failure-diagnostics)).

## Scheduled prompts

`/cron` opens the daemon's [cron jobs](../sessions/scheduling.md). Each row
shows the job's name (or the start of its prompt), its schedule read plainly
(`every day at 03:00`, `once at 2026-10-23 03:00`), how long until its next
fire, its target, whether it is enabled or why not, and what its last fire
did. Under the list, **Details** gives the selected job's target and the
session an agent made it in, its schedule, run count, delivery, template,
and prompt; **History** lists its fires, newest first. The title says when
the daemon's firing is off. The panel refreshes when any client or agent
changes a job, and `/cron` lists the session on screen's own jobs first.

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

`/cron new` opens a new job's form for the session on screen directly.

A job is created and edited as a short form in `$VISUAL` or `$EDITOR`:
`key: value` lines, then the prompt after a `---` line, and for a new-session
job the thread prompt after a `--- thread prompt` line.
Lines starting with `#` explain the fields and are ignored. `model:` takes
the agent's own models (empty), `default_model`, `small_model`,
`utility_model`, or a model key (for an ACP agent, one of its own model
values), and `level:` one of that model's levels by name, such as `high`;
empty is the model's default level, and a name the model does not have is
refused with its levels listed. Leave `level:` as it was shown and the saved
level stays, whatever model you change to. The list and details name the
level (`small_model · medium`), never a number.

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

The fields are those of [a job](../sessions/scheduling.md#a-job), written
as:

- `schedule`: five cron fields, a delay (`in 20m`), or a time
  (`at 2026-10-23T03:00:00Z`).
- `target`: `session` (the session the form was opened for) or `new`.
- `delivery`: `queue` or `steer`, for a session target or a thread.
- `model`: `provider/model` or `provider/model[variant]`; empty for the
  agent's own chain.
- `project`: a project's name, or `no project`.
- `thread_key`: a time format (`%Y-%m-%d`) or a constant.
- `title`, and `title_auto: yes` to let the model name each session.

A new-session job's template starts from the session on screen. Saving
unchanged text changes nothing. A form the TUI cannot read, or that the
daemon refuses, stays open with the reason: `e` edits it again, Esc drops
it.

## Webhooks

`/webhooks` opens the daemon's [webhooks](../sessions/webhooks.md). Each row
shows the webhook's name, its target, whether it is enabled or why not, its
check, what its last event did, and its request counts. Under the list,
**Details** gives its target, the session an agent made it in, its URL (with
a warning when the address works only where cookie's page can be reached;
set [`[public] url`](../engine/server.md#public)), and the rest of its settings.
**Events** lists what it received, newest first; a click on one, or `v`,
opens its request, where ← and → step through the events. The panel
refreshes when any client or agent changes a webhook.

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

`/webhooks new` opens a new webhook's form for the session on screen
directly. A webhook is edited as a form in your editor, as `/cron` edits its
jobs, with the prompt after a `---` line and the thread prompt after a
`--- thread prompt` line. The target is fixed when the form opens. Its
`model:` and `level:` lines work as a [job's](#scheduled-prompts).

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

The fields are those of [a webhook](../sessions/webhooks.md#a-webhook),
written as:

- `check`: empty (the URL alone), `github`, `standard`, `bearer`, or
  `hmac_sha256 header=<name> encoding=hex|base64 prefix=<text>`. Leave
  `secret` empty to have the daemon make one: it is shown once after the
  save, where `c` copies it.
- `filter`: may repeat; every line must match an event.
- `thread_key`: `json:/pointer` or `header:Name`.
- Limits left empty take the daemon's defaults; 0 or less means no limit.

## Forwards

`/forwards` opens the daemon's [forwards](../sessions/forwards.md). Each
shows its handle, kind, title (or route), status, when it ends, its
connections and bytes, and where it is reached.

| Key | Action |
|---|---|
| Enter or `o` | Open a web forward's app in the browser |
| `e` | Change when it ends: the next of 1 hour, 24 hours, 7 days, and never, counted from now |
| `s` | Make a 7-day public link to a web forward and copy it |
| `d` | Delete it, after a second `d`; its connections close and its links end |
| `n` | Make a forward: a form in your editor, with its kind, target, where a TCP or UDP one listens, its title, and its expiry |
| Esc | Close the panel |

## Files

`/files` opens the files of the selected session's machine at the
session's first workspace, and `/files <path>` at that path: an absolute
one, one under the home (`~/…`), or one relative to the workspace. Without
a workspace it opens the first machine that lists its files, at its home.
The listing is on the left, folders first; on the right a preview of the
highlighted file shows the start of a text file, highlighted, and for any
other file its kind and size.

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

The panel also changes files. An action acts on the rows `Space` marked
(`*` before the name), or on the highlighted row:

| Key | Action |
|---|---|
| `Space` | Mark or unmark the highlighted row, and move down |
| `e` | Edit the highlighted text file (up to 8 MiB) in `$VISUAL` or `$EDITOR`; it is saved when the editor exits with changes, only if the file still holds what was opened. If it changed meanwhile, the last line asks: `r` reload (drops yours), `o` overwrite, `k` keep your text in a file on this computer, whose path it shows |
| `R` | Rename the highlighted row, on the last line |
| `n` / `N` | Make a folder (and open it) or an empty file, named on the last line |
| `D` or Delete | Delete for good, after a confirm that names what goes: `y` deletes, anything else keeps |
| `c` / `x` | Copy or cut the rows; the last line shows what is held |
| `p` | Paste into the folder shown, which may be on another place (`m`): a copy, or for a cut a move whose sources go only once each copy is complete and checked |
| `U` | Upload a file or folder of this computer, typed on the last line, into the folder shown; a very large folder asks first |

Copies, moves, and uploads run in the daemon, and the last line shows the
newest with its progress. When an item's name is taken it asks there:
`r` replace (merge, for a folder), `k` keep both (`name (2)`), `s` skip,
or `R`, `K`, `S` for every later one.

A click selects a row and a second click opens it. The path a file tool's
title row names (a read, a write, an edit) is a link: a click opens
`/files` at the file, on the runtime the call ran on.

In the [runtimes panel](#runtimes-panel)'s Attach form, Ctrl+O on the
workspace path opens the same listing as a folder picker, listing folders
only and marking those that hold `.git` or `AGENTS.md`. Its first row,
`. (use this folder)`, chooses the folder shown; Enter on any other row
opens that folder, `u` chooses the highlighted folder, and `n` makes a new
folder. Esc returns to the field unchanged.

## Background calls

A running call of a tool that supports the background (such as `bash` or
`delegate_subagent`) shows a `[background]` button at the right end of its
title row. Clicking it moves the call to the background: the run goes on
while the call keeps running. The model can also start a call in the
background itself.

While the selected session has background calls, a bar above the composer
lists them; clicking it, or `/background`, opens a panel with one row per
call (job, tool, its argument, how long it has run, and who moved it).
Up/Down select a row, `s` or a row's `[stop]` stops that call, and Esc
closes the panel. A stopped call still reports to the model. An ACP agent's
own command, which only the agent can stop, has `[forget]` in place of
`[stop]`, which takes it off the list without stopping it. A subagent
working on its own is listed under its handle; stopping it cancels the turn
it is running. See [Background calls](../reference/tools.md#background-calls)
for what the model sees.

An [ACP agent](../extend/acp-agents.md)'s own command that keeps running
after its call ended (such as Claude Code's background shell) is listed in
the bar too. When it ends, the transcript shows
`◇ ▸ Background: <command> ended`; opening it shows how long the command ran
and its exit code.

## Approvals

An approval docks above the status bar in place of the composer. A session
shows its subagents' approvals and questions as well as its own, so the root
shows the whole tree's; one from a subagent names it in the top border. It
shows the call it gates the way you need to judge it: its title, its
argument blocks, and its preview (such as an edit's diff). Below that,
`why` says what asked (your permission rule and its source, or the model's
own reason), `reviewer` gives the approval reviewer's reason for passing the
call to you, and a last row says what the focused decision does. A
countdown in the top border shows when the request expires, and `d` (or
`details`) shows the full prepared operation and its policy trace.

The decisions follow the request: allow once, allow for the session tree,
reject, or cancel. Left/Right or Tab move between them and Enter answers;
`y` allows once, `a` allows for the session tree, `n` rejects, and Esc
cancels when the request is cancellable. `e` opens a note for a rejection,
which the agent receives with the refusal. While an approval is on top it
owns the keyboard: other typing is dropped rather than landing in the hidden
composer, and keys pressed just as it appears are ignored, so keystrokes
already on their way cannot answer it.

### Permission mode

The [permission mode](../concepts/permissions.md#modes-and-approvals) shows
in the bottom bar, `⚠ yolo` in the warning colour. Click it, or run `/mode`,
to choose `auto-approve`, `auto-approve-n`, `auto-approve-y`, `ask`, or
`yolo` from a list that says what each does. In `/permissions`, `m` opens the
same list. An ACP agent's own modes cycle with a click. While a new-session
draft is open, the mode is the draft's own, starting as the daemon's
[`[approval] default_mode`](../engine/approval.md).

## Questions

An [ACP agent's question](../extend/acp-agents.md#questions-from-the-agent)
docks in the same place, titled `<agent> asks · waiting on you`, while no
approval is on top. A form lists its fields: radios for a choice, boxes for
a multiple choice and for yes or no, and a line for text and numbers. Tab and
Shift-Tab move between the fields and the buttons, the arrows between a
field's choices, Space picks a choice or flips a box, and Enter picks and
moves on, or presses the focused button. **Submit** names a field that does
not fit; **Decline** and **Cancel** (Esc) answer at once. A page to open
shows its host and URL, with **Copy link** (`c`) and **Done**.

## Notifications on other devices

The daemon can push a notification to a phone or a browser when a session
needs you (turn them on in the web client; see
[Notifications](web.md#notifications)). It pushes nothing for the session
the TUI shows while its terminal has focus and you used it in the last two
minutes. In a terminal that does not report focus (or inside a multiplexer
that does not pass it on), the push still comes.

## Runtimes panel

`/runtime` has two views; `m` switches between them, and Esc closes the
panel.

**Attached runtimes** lists the selected session's runtimes: each
attachment's name, runtime and capability (`labpc/coding`), workspace, and
status (`starting`, `ready`, `reconnecting`, `failed`, `stopped`, or
`not running`), with its MCP servers counted by state. The details pane
shows what the capability offers, its platform, why a failed instance
failed, and each MCP server with its state, tool count, and error.

| Key | Action |
|---|---|
| `a` | Attach a runtime: type to filter every capability of every runtime, Enter to choose, then its workspace path when it takes one (Ctrl+O picks a folder) |
| `d` | Detach the selected attachment |
| `r` | Retry its instance now, for example after fixing why it failed |
| Tab | Move to the selected attachment's [tool groups](../sessions/index.md#tool-groups-and-skills): ↑↓ pick a group, ←→ step it through on, deferred, and off, `d` resets it; Tab or Esc moves back |

The daemon refuses attaching and detaching while the session has an active
run. The path is resolved on the runtime's machine (see
[Runtimes](../runtimes/index.md)). Before a new session's first prompt, the
view edits the runtimes that session will attach, starting from `global`
and the `coding` capability at the TUI's directory; each one starts as soon
as it joins the list, so a failure shows before the session exists.

**Machines** lists the daemon's machines and the runtimes on each, with
their MCP servers (tools by the servers' own names, and those their filters
left out) and the ACP agents they offer.

| Key | Action |
|---|---|
| `n` | Rename the selected machine |
| `v` | Move the selected runtime to another machine |
| `u` | Unpin it, so it follows the machine it reports |
| `g` | Merge the machine into another |
| `f` | Forget the machine or runtime |
| `s` | Open `/mcp` with the runtime's servers only, where `n` adds one |
| `a` | Open the runtime's ACP agents |
| `c` | Connect a runtime the daemon starts from a template, to try that it starts |
| `d` | Disconnect it until a session, run, or delegation needs it again |

In a runtime's ACP agents, `n` declares one (its ID, command as a JSON
array, environment, description, and whether it is enabled), `e` edits the
selected one, Space enables or disables it, `d` removes it (its documents
stay), `o` opens its document in your editor, `t` writes a template over
it, and Esc returns to the machines. Every change is written to the
runtime's `[runtimes.<id>]` table in the daemon's `config.toml`, and a
connected runtime takes it at once.

When an MCP server or runtime a session uses fails to connect, or drops and
does not reconnect, the TUI adds an error row to the session naming it and
the reason (see
[MCP connection lifecycle](../extend/mcp.md#connection-lifecycle)).

## Usage dashboard

`/usage`, or a click on the cost in the bottom bar, shows the selected
session's usage and its whole delegation tree's: requests, input, output,
and reasoning tokens, cache reads and writes, cache hit rate, estimated
cost, and a per-model breakdown. `unpriced` means the configuration lacks a
rate the tokens need, and `n/a` that a hit rate cannot be computed. See
[Usage and cost](../sessions/usage.md).
