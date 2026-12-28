# Web

`cookie daemon` serves a web client on the same port as its client endpoint.
Open it in a browser on the daemon's machine, or on a laptop or phone that
reaches that port (see [Remote access](../daemon/remote-access.md)). It does
what the TUI does with the daemon's sessions and the daemon itself: chat,
approvals, subagents, history edits, goals, attachments, skills,
permissions, runtimes and machines, MCP servers, providers, the
configuration, memory, scheduled prompts, and plugins. The one thing it
cannot do is offer its own machine as a runtime: a browser has no workspace
to share, so the page uses the runtimes the daemon already has, while the
TUI's machine can [dial in](../runtimes/dial-in.md) as one.

## Opening the page

The daemon takes the page's connection from any origin, and the token is the
guard (see [Web clients](../daemon/remote-access.md#web-clients)). Print the
page's address with the token:

```sh
cookie web          # prints http://127.0.0.1:7419/#token=<token>
cookie web --open   # also opens it in the system browser
```

`cookie web` finds the daemon like `cookie attach`:

- `--url` and `--token` (or `COOKIE_DAEMON_TOKEN`) first;
- then `[server] url` and `[server] token` in this machine's `config.toml`.

The page is the client URL with `ws` turned into `http` (`wss` into
`https`) and the final `/ws` dropped. The daemon also prints the page's
address, without the token, after its ready line.

The token travels in the address's fragment (`#token=`), which a browser
never sends to a server. The page keeps the token in the browser's
`localStorage` under the daemon's URL and removes the fragment from the
address bar.

## The connect screen

- **Daemon URL.** The page fills it in from its own address: `http` becomes
  `ws` and `https` becomes `wss`, the host and port stay the same, and `ws`
  is added to the page's directory. You can edit it; the page remembers the
  last URL it connected to.
- **Token.** It comes from a `cookie web` link, or you paste `[server] token`
  from the daemon's `config.toml`.
- **Connecting.** With both a URL and a token, the page connects without a
  click.
- **Forget this daemon** deletes the stored token, the sessions the browser
  [kept](#sessions-kept-on-the-device) of it, and stops the daemon's
  [notifications](#notifications) in this browser. Once connected, the
  same button is in the connection panel and in Settings › This browser,
  behind a confirmation.
- **A refused connection.** A browser gives the page no reason when the
  daemon refuses or closes its connection before the handshake, or nothing
  answers. The page says so and asks you to check the daemon URL and that
  the daemon is running.
- **Theme.** The theme button at the foot of the sidebar (in the header of
  the connect screen) cycles through system, light, and dark.

## The connection

Once connected, the foot of the sidebar shows the connection's state:
connected, connecting, reconnecting, or offline. Hover over it for the
daemon's address and version, or click it for a panel with them,
**Restart daemon** (see [Restarting the daemon](#restarting-the-daemon)),
and **Forget this daemon**.

- **Dropped connection.** The page redials on its own, waiting a little
  longer after each try, under the same client identity. A notice over the
  top of the page counts down to the next try and says which attempt it
  is; the reason the connection closed is in its tooltip. Its **Retry now**
  redials at once, and so does the page when the network comes back or the
  tab shows again. Once reconnected, the open session is read first, and
  its title bar says **Syncing…** until it has caught up.
- **A daemon that does not answer at launch.** The page opens anyway, from
  its kept files, and waits for the daemon like a dropped connection does:
  the same backoff, **Retry now**, and redialing at once when the network
  comes back or the tab shows again. A refused token or a daemon that
  refuses the protocol still ends on the connect screen's error, since
  waiting would not change it.
- **Times.** The page shows every time by the daemon's clock, so a browser
  whose clock is off does not write "in 3 minutes" or "-2m".

## Setting up a daemon

A daemon that is not set up yet (no agent can run, or its default agent is
missing; see [Set up](../quickstart.md#set-up-model-providers-an-acp-agent-or-both))
offers a first-run sheet when the page connects. Its steps start from what
is already configured, with **Back** and **Next**, a check on each step
done, and a dashed number on each step skipped:

1. **How agents run**: **Model providers**, **An ACP agent**, or both. The
   steps below follow the choice.
2. **Provider**: the common providers first (Anthropic, **ChatGPT** with a
   ChatGPT plan and **OpenAI** with an API key as two choices, Google,
   OpenRouter, and LM Studio for local models); a press opens its connect
   form, the same as Settings › Providers. **All providers…** lists and
   searches the whole catalog.
3. **Models**: the default model and its fallbacks. The models chosen sit on
   top in fallback order, each with its effort and a × to take it out;
   below, the connected providers' models, searchable. **Next** waits for a
   default model. **Customize helper models** (folded) picks the small and
   utility models.
4. **ACP agent** (the ACP path): the daemon's presets (Claude Code, Codex,
   Antigravity CLI) or **Another ACP agent**; where it runs, **on every
   machine** or **on this daemon's machine only**; and its ID, command,
   environment, description, and whether it
   [searches its own tools](../extend/acp-agents.md#tools-on-demand).
   **Add ACP agent** declares it at once, and each runtime that offers it
   has a **Check**, which starts the agent there and says whether it works.
5. **Tools** (optional): MCP servers that need no login, from the daemon's
   presets, and **New sessions start with**, the default agent.
6. **URL** (optional): where you open Cookie from, so its links to files
   and apps work there: **Only this computer**, **My other devices too**, or
   **Other people too**, which also gives share links and webhooks a
   [public address](../daemon/remote-access.md#public-share-links). On a page
   opened from another computer, its URL is filled in.
   **Check** asks the daemon whether a URL reaches it; one that does not
   can still be saved.

**Finish** stays disabled, with what is still needed beside it, until the
daemon would be set up. It ends on a summary of the settings written and
**Start your first session**. **Not now** closes the sheet; the browser
remembers it for this daemon, and Settings › **Set up Cookie** opens the
sheet again at any time. Finishing in one tab closes the sheet in the
others. On a phone the sheet fills the screen.

## Layout

The browser keeps the page's widths, folded sections, and view choices, so
they come back on the next visit.

- **The sidebar.** One column on the left holds the whole page's
  navigation: **New session**, then the views in two columns (on a phone,
  a grid of tiles), then the sessions by project (see
  [The session list](#the-session-list)), and at its foot **Settings**, the
  connection, and the theme button. On a desktop, drag its right edge to
  resize it (or focus the edge and use the arrow keys, Home and End);
  double-click it, or press Enter on it, to go back to the default width.
  The views, in the sidebar's order:
  - [**Agents**](#agents): the agent documents and their presets;
  - [**Skills**](#skills): the skills sessions can use;
  - [**Memory**](#memory);
  - [**Assets**](#assets): the projects' and sessions' assets;
  - [**Files**](#files): every connected machine's files, when the daemon
    offers them;
  - [**Sharing**](#assets): the live share links, while there are any;
  - [**Machines**](#machines): the daemon's machines and its runtimes;
  - [**MCP**](#mcp-servers): every runtime's MCP servers;
  - [**Schedules**](#schedules): the daemon's cron jobs;
  - [**Webhooks**](#webhooks);
  - [**Forwards**](#forwards);
  - [**Usage**](#usage): cost and tokens across sessions;
  - [**Settings**](#settings), at the foot: **Set up Cookie**,
    `config.toml`, providers, plugins, and this browser's preferences.

  Choosing a session (or New session) returns to the conversation, and so
  does browser Back from another view.
- **The title bar** has the sidebar button, the session's title, its ID,
  its live badges, and the ⋮ menu of the session's commands.
  - **Title.** Click it to rename the session (see
    [Renaming and deleting](#renaming-and-deleting)). While a subagent's
    session is open, the title is a path from its root, such as
    `Fix the greeting › reviewer: check tests`: click a parent to go up to
    it.
  - **ID.** The ID other sessions and the CLI reach the session by
    (`cookie cron create --session <id>`); a click copies it. A subagent's
    has its handle before it, which a click copies too. ⋮ › **Copy session
    ID**, and a session row's ⋮ and right-click menus, copy it as well.
  - **Badges**, each only while it is live: the calls running in the
    background, the approvals waiting, the prompt cache (the minutes it
    stays warm, or *cache expired*; see
    [before the cache expires](../sessions/compaction.md#before-the-cache-expires)),
    the next fire of a [scheduled prompt](#schedules) into the session, the
    active [forwards](#forwards), and the context's use as a ring with the
    session's cost beside it (`42% · $0.31`). Each tooltip says more; a
    click opens its tab in the session panel, and the cache and cost open
    **Usage**.

  Below the transcript are the composer and the bottom bar.
- **Widths.** From 1024 px wide the sidebar is pinned beside every view, and
  the sidebar button hides and shows it. From 640 to 1023 px (a tablet, an
  unfolded foldable) the sidebar button shows the sidebar as the page, over
  the view, and the page opens on it. Narrower is a phone; see
  [Phones](#phones).
- **Sheets.** The session's panels open as a sheet on the right (from the
  bottom on a phone): approvals, the agent, model, permission mode, and
  preset pickers, compacting, skills, a message's actions, and the ⋮ menu.
  Usage, permission rules, the session's runtimes, files, the goal,
  background calls, the session's schedules, webhooks, and forwards, and
  the diagnostics filter are the tabs of one sheet, the **session panel**,
  whose tabs carry the same counts as the badges. **Usage**, **Runtimes**,
  **Files**, and **Goal** are tabs with their names; the rest are under
  **More**, which marks a hidden tab with something live.
  - **Schedules** lists the cron jobs that fire into the session, those an
    agent made in it, and the job that started it, each with its next fire,
    its switch, and **Run now**, **Edit**, and **Delete…**; then **Schedule
    a prompt** for this session.
  - **Webhooks** lists the same three groups of webhooks, as rows of the
    [Webhooks](#webhooks) view; then **Add a webhook** for this session.
  - **Forwards** lists the forwards the session's agents made, as rows of
    the [Forwards](#forwards) view.

  Browser Back (a phone's Back gesture too) and Escape close a sheet. A
  sheet or dialog takes the keyboard's focus when it opens, keeps **Tab**
  inside itself, and gives the focus back to the button that opened it.
- **Right-click.** With a mouse, right-clicking a session's row opens its
  actions at the pointer, and right-clicking a project's header shows its
  buttons. Shift+right-click, and right-clicking selected text, a link, a
  field, or code, keep the browser's own menu.
- **Long lines** in code, diffs, and terminal output scroll inside their
  block, and a table wider than the reply scrolls sideways.

## The session list

The list shows every session, grouped by [project](#projects).

### Rows

Each session shows its title, then on the line below where it runs, as
badges, and the relative time it is ordered by. Hover over a row for its
status and every workspace with its machine, runtime, and path; hover over
the time for when the session was created and last active. On hover the
time gives way to the row's ⋮, whose menu has every action of the row:
Rename, Pin, Move to project…, Mark read or unread, Share conversation…,
Copy session ID, and Delete….

- **Marks.** A mark before the title says the session's state: it waits for
  your approval or answer (in it or one of its subagents), it runs, it waits
  on something that will start its next run (a scheduled job, a background
  call, a subagent, its goal, or a plugin's or runtime's producer; the
  tooltip lists them), it is [held](../sessions/held.md), a daemon restart
  interrupted it, or its last run failed. With none of these, a dot marks
  it unread. A session a scheduled prompt started has a clock that opens
  its job in [Schedules](#schedules), and one a webhook started the
  webhook's mark, which opens the webhook.
- **Badges** show machines, not runtimes, and the `global` attachment never
  counts: one runtime shows its machine and its workspace, as `~/web`;
  several on one machine show the machine and the workspaces; more than one
  machine shows a badge for each, in the order the session attached them.
  A root's badges also count where its subagents work (see
  [Delegating to runtimes](../sessions/delegation.md#badges)). Each machine
  keeps one colour in every row and browser, and the dots marking runtimes
  elsewhere take it too. When the line is too narrow, workspaces shrink
  first, then the last machines give way to a **+N** badge.
- **Subagents.** A session with subagents has a chevron before its badges;
  see [Subagents](#subagents).

### Order, unread, and pins

Within each project, **No project**, and each set of sibling subagents,
pinned sessions come first, then active sessions (needing your input,
running, held, or waiting on something that will start their next run) and
unread results, together, newest first by your last message or the parent
agent's; then the rest, newest first by last activity. Opening a finished
unread session keeps it in its place until you switch sessions or leave
Chat.

A session that finished, or that waits for you, while you were away is
unread: no client showed it in a visible, focused window used in the last
2 minutes. Its title is bold with a dot before it, and the sidebar button
has a dot while the sidebar is hidden. Showing the session clears it in
every client; a row's ⋮ has **Mark read** and **Mark unread** too.

⋮ › **Pin** pins a session and **Unpin** lets it go. A pinned session stays
at the top of its list, shows in a folded project section, and is listed
whatever the filter's date says. Pins are the daemon's, so every client
shows them.

### Searching and filtering

Above the sessions, a row holds a chip naming what the filter shows
(**7 days**, with how many other filters), the select button, the
magnifier, and the filter button.

- **Searching.** The magnifier turns the row into a search box: the list
  shows only the sessions whose title holds what you type (any case), in
  folded project sections too. **Escape** or **×** closes it.
- **Filtering.** The filter chooses how far back the list reaches (24
  hours, 7 days, the default, 30 or 90 days, all time, or **Dates…**, from
  one day to another in the browser's time zone), and which agents and
  machines the sessions run on (any while none is chosen). Pinned, unread,
  and busy sessions always show whatever the date. A dot on the button says
  the filter differs from its default; **Reset** goes back to it.
- **Older sessions.** When the default 7 days hold no sessions of their own,
  the list rolls back to the 7 days up to the newest session's last
  activity, and the summary says **Since** its first day. A list the filter
  leaves empty while older sessions exist offers **Change the filter**. See
  [where sessions are stored](../sessions/index.md#where-sessions-are-stored).

### Renaming and deleting

- **Renaming.** Click the title in the title bar, or choose ⋮ › **Rename**
  (on a row, or right-click it): the title becomes a field. **Enter**
  saves, **Escape** or clicking elsewhere keeps the old title, and an
  emptied field goes back to the automatic title. See
  [Titles](../sessions/index.md#titles).
- **Deleting.** A row's ⋮ › **Delete…**, or a right-click (on a touch
  screen, a press of about half a second), asks in the row, naming the
  session; **Delete** removes it and its subagents for good. When the
  daemon refuses, the row shows why. See [Delete](../sessions/index.md#delete).
- **Selecting several.** The select button turns the list's header into a
  selection bar: a click on a root session's row selects it, **Shift**+click
  selects a range, **Select all** selects every root row the list shows, and
  a project header's checkbox selects its sessions, folded ones included.
  **Mark read**, **Mark unread**, and **Delete** act on the selection;
  Delete asks once, and a tree that cannot go is skipped and stays
  selected, with the reason in the status line. **Done** leaves select
  mode.
- **Owned elsewhere.** A session another cookie process owns opens as a
  read-only snapshot. Its composer says why and offers **Fork to
  continue**, which forks the whole conversation into a session of your
  own.

### Projects

The list has a section for each [project](../concepts/projects.md), oldest
project first, then **No project**.

- **Headers.** A project's header shows its emoji and name; its tooltip
  names the runtimes its defaults attach. Click it to fold or unfold the
  section. A folded section still shows its running sessions and those
  waiting on a producer, its unread sessions, and the session the page
  shows. **+** starts a new session in the project. Hover over a header (on
  a touch screen, press it) for its pencil, which opens the project editor,
  and its trash. The folder button beside **New session** makes a new
  project.
- **Moving a session.** A row's ⋮ › **Move to project…** lists the projects
  and **No project**. The session keeps its runtimes and agent; its next
  message sees the project's memory and `AGENTS.md`.
- **Deleting a project** asks first, saying how many sessions and memories
  go with it; the daemon refuses while one of its sessions runs.
- **The project editor** opens on the right (filling a phone's screen): the
  name; the emoji; the runtime cards a new session in the project starts
  with, as on [New session](#new-session), with **Use this session's
  attachments**, each selected card's **Tools** row, and a **New sessions'
  skills** list; the default agent and its preset, or **None**; the
  project's `AGENTS.md`; and a way to its memory folder. **Save** sends the
  whole change at once; if the project changed meanwhile, the editor says
  so and offers **Reload**, which drops your edit.
- **Emoji.** The picker lists common emoji by category, with a search by
  name; the field below it takes any one emoji. **No emoji** clears it.

## New session

The page asks *What should cookie work on?* above the composer, with one row
of chips for what the session gets: **Project**, **Runs on** (the machine
and the runtimes selected, such as `devbox · global + coding`), the
**folder** a coding runtime works in, and **Tools & skills**. Runs on and
the folder open a panel that leads with the **Folder**: a field with
**Browse…**, the folders recently used on that runtime, and **No folder**
(chat and the daemon's tools only). Choosing a folder selects the coding
runtime at it. Under **Advanced: runtimes, tool groups** are the runtime
cards.

There is no Start button: **sending the first message creates the session**
with the selected cards, starting every runtime that is not running, and
the message goes to it. Only `global` is selected to start with: such a
session has no workspace, and hands work that needs files or commands to
subagents on the runtimes it names (see
[Delegating to runtimes](../sessions/delegation.md)). You draft the first
message right away, with files and the agent, model, preset, permission
mode, and rules, as in any session.

- **Project.** The section whose **+** you used, else **No project**, or
  **New project…**. A project whose defaults attach runtimes prefills the
  cards with them, and gives the bottom bar its default agent and preset.
  An agent that is gone, or cannot start a session, leaves the usual one,
  and the status line says so.
- **Cards.** The runtimes show as cards grouped by machine, this daemon's
  first. One is `global` (the daemon's own tools, MCP servers, and memory),
  and one each runtime capability that takes a workspace. Each says whether
  its runtime is **ready**, **starts on use**, or **offline** (a dial-in
  runtime not connected, which cannot be selected). Click a card to select
  or deselect it.
- **Workspaces.** A selected card asks for its workspace, suggesting
  directories this browser and other sessions used there; any path works.
  A card takes one workspace, and a second coding runtime on the same
  machine is refused. While a field is empty, the first message waits in
  the composer. Under the cards, a line shows where the session will work.
- **Tool groups and skills.** Each selected card has the same **Tools** row
  as the [Runtimes](#runtimes) tab; one not selected says what it would
  bring. Then **Skills**: those the selected cards bring, each with a
  switch. Both are in the **Tools & skills** panel.
- **When the session cannot be created.** A runtime that fails to start,
  refuses its workspace, or is offline stops the whole creation: no session
  is made, and the message, with its files, goes back into the composer.
  The daemon's reason shows on the card of the runtime it names, or in a
  line above the composer. Change the cards and send again. The page never
  falls back to the daemon's own directory.

## Subagents

A session whose subagents wait for you or run shows chips on its row's
second line: **✋ N waiting** (for you) and **⟳ M running**, each listing its
subagents on hover. A click on either expands the row's tree, as its
chevron does; with one subagent waiting, **✋** also opens it. Subagents
have no Delete: they go with their root. The tree has two states, which the
chevron, a chip, or a click on the open session's own row switches:

- **Collapsed** (the default): only the chips, and the subagent you have
  open, under its ancestors.
- **Expanded:** each subagent on one line, with its mark, its agent, its
  task, and its time; the active ones lead, and the idle and archived ones
  fold behind their counts. The open session's subagents nest under their
  parents; another session's are flat, each naming who delegated it. Click
  one to open it.

## The transcript

Markdown is rendered with any HTML in it shown as text, except that a
`<br>` breaks the line (in a table cell too) and a `<details>` block shows
its summary in bold and its text. Links open in a new tab, but only `http`,
`https`, and `mailto` links; a plain `https://…` URL in the text is a link
too, but never in code or math; images show as links. A GFM alert
(`> [!NOTE]`, `[!WARNING]`, …) shows its kind as a title, footnotes show
their labels, and a task item's checkbox stands in for its bullet.

Once a session has two or more machines, each call names the machine it ran
on, as does its approval card, and a folded row lists the machines its work
touched. Paths show under the home directory of the runtime they belong to,
as `~/web`.

### Scrolling and history

- **Following the end.** While a reply streams, the transcript stays at its
  end. Scrolling up in any way stops that at once: the view stays where you
  left it until you scroll back to the end, press **Latest**, or send a
  message. Going back to a session opened earlier in the tab returns to
  where you left it.
- **Opening a session.** A session opens at its newest messages, long tool
  results cut until you load them. The title bar and the composer work
  while it loads.
- **Older messages.** Scrolling up reads older messages a page at a time,
  and what you are reading stays where it is as they arrive. A long session
  keeps only the rows near what you are reading on the page, so it scrolls
  and streams as fast as a short one; find in page (`Ctrl+F`) and printing
  reach only those rows, so scroll up to search older messages.

### What the model reads

- **Context.** Pinned at the top, one muted line, **Context: prompt, N
  tools, memory**, opens to the system prompt of the session's last run
  (for an ACP agent, what cookie gave its session), with `· next: <agent>`
  when the bottom bar's agent differs; the tools the last model request
  offered, the provided and the
  [searchable](../reference/tools.md#deferred-tools) ones under their own
  headings, where **[see full prompt]** opens the deferred tools prompt as
  the model reads it; and the memory snapshot the first run read.
- **Everything else the model reads** beyond the conversation has a
  collapsed row where it enters, each opening to the exact text: AGENTS.md,
  a loaded skill, the memory snapshot (again whenever it changes), a
  compaction summary, the parent's conversation a subagent starts from, and
  an ACP agent's first-prompt context. A reply an interrupt cut off quotes
  the marker later requests follow it with. Under a tool call's output
  comes what its result sent the model beyond the tool's own output: a
  [loop warning](../engine/models.md#loop_warning), the messages the tool emitted,
  and the marker that stands for the output once it left the model's
  context.

### Agent work

By default each reply's thinking and tool calls fold into one row above the
reply: `Working… 42s` while it works, with the latest line of its thinking
and the call running now, then `Worked for 1m 23s · 7 tool calls` (with
`· 1 failed`, or `Stopped after …` when the run was stopped). Click the row
to open the work; once you scroll past an open row, a copy of it stays
pinned at the top, and clicking that copy folds the work. Text the agent
writes between calls shows in full, splitting the work into a row before it
and a row after it. A call waiting for your approval stays outside the
fold. Settings › Display › **Full** shows every thinking block and tool
call instead.

- A run longer than the history a session opens with folds what is not
  loaded yet into its row (`40+ tool calls`); opening the row reads the
  rest as you scroll to it.
- A silent reply, an agent's `<no_reply/>`, is a folded `No reply` row that
  opens to the agent's note; silent runs, with the messages that woke them,
  fold into one row (`3 quiet wake-ups · 2m 4s`).
- The pictures, videos, and PDFs the agent's calls returned to it are
  counted on the row and show under it as a strip of thumbnails. Clicking
  one opens the media viewer, whose **Show call** opens the work at the
  call that returned it; a PDF opens beside the chat.

### Replies and tool calls

- **Replies** end with a footer line, `14:02 · ⚡ 42.1 tps · 12.5K ctx ·
  $0.0040`: when it was written, generation speed, the context the reply
  left, and its estimated cost when every request was priced, with
  `· interrupted` when its run was. Only a run's final reply has one. A
  thinking block reads `thinking…` while it streams, then `thought for
  12s`.
- **Code blocks** have a copy button once complete; it copies the code as
  written.
- **Math**, TeX between `$…$` or `\(…\)` within a line and `$$…$$` or
  `\[…\]` on lines of their own, is typeset with KaTeX; a formula it cannot
  read shows as written. Copying a formula copies its TeX. Prices such as
  `$5 and $10` stay text, since a `$` that opens math must touch the
  formula.
- **Tool calls** are one line each until you open them: an icon for the
  kind of tool, the title, the primary argument, and the status. While a
  call runs, its latest progress follows the title. A call waiting for your
  approval says **approve?**, which opens the approvals, and a running call
  that can move to the background offers **background**.
- **An open call** (click its line, or Enter) shows its whole title, its
  arguments, then its output, each kind of block in its own view: code
  highlighted, diffs with the file's line numbers, terminal output with its
  colours, tables, JSON, links, session links, and media. Long output
  shows its first lines and "… N more lines (click to expand)"; output the
  tool cut offers **Show the complete output**.
- **A delegate call** names the subagent it started with its handle and an
  **open** link; while the subagent runs, the row says what it is doing.
  Done and folded, the row quotes the first lines of its report.
- **Images and videos** open in the media viewer when clicked. It zooms
  with the wheel, a pinch, its buttons, or `+`, `-`, and `0` (fit); a drag
  moves the zoomed file; a swipe or arrow steps through its group. A video
  plays there, with Space, `,` and `.` (a frame), and Left and Right (five
  seconds). Escape, ✕, or a click beside the file closes it.
- **Producers' messages** (goal control and reminders, background-call
  reports, delegation reports, plugins) show as one folded line with their
  summary; click one to read it whole.
- **Diagnostics** in the session panel picks which diagnostic rows the
  transcript shows.

### Copy, revert, and fork

Your messages show the files they attached, and under each, icons
**copy** it, **revert** to before it (its text comes back into the
composer), or **fork** a new session that ends before it. A finished reply
has the same icons under its footer: **revert** keeps the reply and removes
what came after, and **fork** ends the new session with it. Other text the
agent wrote has **copy**, and once the run finished **revert** and
**fork** at that text. A compaction's divider has **Revert**, which
reverts to before the compaction, **Cancel** while it runs, and **Retry**
after a failed one. A revert or a fork asks first. Icons and times show while the
mouse is over a message. On a touch screen, a long press on a message or
reply opens the same actions in a menu. See
[Revert](../sessions/index.md#revert) and [Fork](../sessions/index.md#fork)
for where each cuts and when the daemon refuses.

## ACP agents

In a session of an [ACP agent](../extend/acp-agents.md), typing `/` in the
composer lists the slash commands the agent offers, marked **agent**.
Choosing one that takes input puts `/<name> ` in the composer for it; one
that takes none is sent. The agent's plan shows in the transcript as a
checklist, its own tool calls name it, and its notices show where they
arrive. A command of the agent's that ran in the background (such as Claude
Code's background shell) shows a **Background: … ended** row when it ends;
opening it shows how long it ran and its exit code. A message steered into
the agent's running turn stays in the queue box until the agent takes it.

## The composer

One line to start, growing to five lines as you write. The paperclip (and
on a phone the camera) is at its bottom left, and round buttons at its
bottom right:

| The session | The box | The buttons |
|---|---|---|
| idle | empty | **Send**, disabled |
| idle | has text or files | **Send** starts a run |
| running or compacting | empty | **Stop** cancels it, as Escape twice does |
| running | has text or files | **Queue** and **Steer** |
| [held](../sessions/held.md) | either | **Resume**, which sends the text too; **Send** when its agent was deleted |

Steer and queue are explained in
[Many clients at once](../concepts/clients.md#many-clients-at-once).

### Keys

- **Enter** sends, steering a running run.
- **Alt+Enter** queues the message behind the run.
- **Shift+Enter** or **Ctrl+J** inserts a newline. On a touch screen the
  keyboard's return key inserts a newline and the Send button sends.
- **Escape** twice cancels the run, or a compaction in progress; the first
  press only says to press it again. Cancelling stops the run's tool calls
  at once (see [Cancelling a run](../reference/tools.md#cancelling-a-run)).
  With a sheet, a menu, or the filter open, Escape closes that instead.
- **Up** in an empty composer takes back your newest pending or queued
  message.
- **/** at the start lists the commands that match (the ⋮ menu's, and
  `/model`): **Up** and **Down** pick one, **Enter** or **Tab** runs it,
  **Escape** closes the list, and **Ctrl+Enter** sends the text as a
  message after all.

While an input method (for Chinese, Japanese, or Korean) composes, Enter
and Escape are its own. Each button's tooltip names its key.

Each session keeps its own draft, text and files: opening another session
shows its draft, and coming back brings yours back. A message a session did
not take goes back to its draft. The drafts' text stays in the tab's
session storage, so a reload keeps it; it never goes to the daemon.

A status message, such as an error, shows for a few seconds as a tip over
the composer's top left corner, then dims out.

### The queue box

The strip at the top of the composer lists everything that waits for the
session's model and was not sent to it yet, in the order the model gets it:
your steered and queued messages, and what came in for the session (see
[Held sessions](../sessions/held.md#while-it-is-held) for the kinds). Each
row has a tag for its kind and its text.

- A message of yours, or another client's, has **Edit**, which takes it
  back into your composer. A queued one also has **Send now**, which takes
  it back and steers it in at the run's next step.
- Anything else opens whole in a sheet (click its text, or **View**).
- The restart notice has a **×**, which dismisses it.
- The box shows three rows; with more, the third is `+N more`, which shows
  them all.

A held session's line at the end of the transcript says why it is held, and
**Resume** takes the place of Send and Queue until you resume it. When the
session's agent was deleted, the line names it and Send stays: what you send
waits, and the line's **Pick agent** opens the agent sheet, where picking
one runs it. A subagent's line has no button, since only its agent coming
back lets it go on.

### Attaching files

Attach files with the paperclip, by dropping them on the page, or by
pasting them; on a phone, the camera button takes a photo. They upload at
once and wait on the draft as chips; the × on a chip removes it, or cancels
its upload. Send waits until every upload has finished. A new session's
files upload once the first message has created the session. An upload a
dropped connection interrupts goes up again once the page reconnects.
If the page finishes reading a file while you’re in another session, it
skips that file and tells you.

- Every file is offered once a model is selected; the camera only for a
  model that takes images. Only a file over the daemon's 25 MB upload limit
  is refused. See [Attaching media](../sessions/media.md) for what each
  model gets and the label it sees for the rest.
- A chip says what the model will get: nothing for a file it gets,
  **linked** for one it sees by its label but can fetch with
  `read_artifact` or `transfer`, and **model can't read it** for one
  nothing it has can read. The tooltip gives the reason. The file is still
  sent.
- An image too large for the model or the daemon is offered as **Downscale
  and attach**; **Dismiss** attaches it as it is.

### Dictation

When the daemon has [voice input](../engine/server.md#speech) backends, a
microphone sits beside Send; **Ctrl+Shift+Space** in the composer starts it
too. While it records, the composer's row becomes a recording bar: × (or
Escape) cancels, a clock runs against the daemon's limit, and ✓ (or Enter)
stops. The daemon transcribes the recording and the words join the end of
the draft; with **Settings › Display › Dictation** set to send them, they go
as the message at once. When every backend fails, the bar says why, with
**Retry** and **Discard**. The recording is never kept. The browser offers
the microphone only over https or on localhost.

## Session commands

The ⋮ menu in the title bar has the session's commands, each opening a
sheet: **Compact context**, **Goal**, **Schedule a prompt** (the job form
in [Schedules](#schedules)), **Add a webhook** (the form in
[Webhooks](#webhooks)), **Skills**, **Background calls**, **Schedules**,
**Webhooks**, **Forwards**, **Runtimes**, **Permission rules**, **Usage**,
**Diagnostics**, **Agent preset**, **Share conversation**, and **Copy
session ID**. Most open the session panel at their tab.

- **Compact context** takes an optional **Focus** (what the summary should
  keep). While it compacts, the sheet offers **Cancel compaction**. See
  [Compaction](../sessions/compaction.md).
- **Goal.** The bar above the composer shows the root session's
  [goal](../sessions/goals.md); its **Pause**, **Resume**, and **Cancel
  goal** follow the goal's state. Click the bar for the **Goal** tab: the
  full objective, any blocker or evidence, and the requirements. Start a
  **New objective** there.
- **Background calls.** While the session has calls running in the
  background, a bar above the composer lists them. Click it to see how long
  each has run and stop one. An ACP agent's own command has **Forget**
  instead, which takes it off the list without stopping it. See
  [Background calls](../reference/tools.md#background-calls).
- **Skills** lists the skills you can run, searched as you type: pick one,
  give its arguments, and run it. Each has a switch, which leaves it out of
  what the agent sees in this session, and ↺ resets it.
- **Permission rules** shows the session's rules by action, each with where
  it comes from. Click an effect to override it, the pencil to edit an
  override, or × to remove it. The form takes a rule as `action @ runtime`
  (the runtime optional), a pattern, and an effect, and flags a name the
  daemon would refuse. While a new session is composed, it edits the rules
  the session will be created with. See
  [Permissions](../concepts/permissions.md).

## Approvals and questions

- **Approvals.** When a tool call needs an answer, the title bar's badge
  says how many wait. Open it to approve once, approve for the session
  tree, or reject. A session shows its subagents' approvals and questions
  too, so the root shows the whole tree's; a card from a subagent names it,
  and clicking the name opens it. When the approval reviewer passed a call
  to you, the card gives its reason.
- **Permission suggestions.** An approval card can offer **Always allow
  `<pattern>` in this session**, which approves the call and adds the rule
  for the session; its pencil edits the action and pattern first.
  **Permissions › Suggestions** sets which suggestions are offered. In
  **Permissions › Rules**, a rule you accepted is marked **You**, and one
  the reviewer created is marked **Approval agent**, with its reason.
- **Questions.** An
  [ACP agent's question](../extend/acp-agents.md#questions-from-the-agent)
  shows as a card above the composer, naming who asks (with *1 of N* when
  several wait). A form lists its fields; **Submit** names the first field
  that does not fit, and **Decline** and **Cancel** answer at once. A page
  to open shows its whole URL and an **Open** link, then **Done**.

## The bottom bar

Below the composer (above it on a phone; see [Phones](#phones)):

- **Agent, model, and permission mode**, three chips, each opening its
  picker.
  - The **agent** picker lists the agents, with the runtime an ACP agent
    would run on. One that cannot run now is dimmed with why (no model; no
    connected machine offering it; a missing inherited document), and one
    you turned off is not listed. **Edit agents** opens the Agents view.
  - The **model** chip names the model and its effort (`Opus 5.5 · High`).
    Its menu searches the models by name, provider, and ID, and keeps the
    **effort** control at its foot: the levels the model (or ACP agent)
    offers, with **Reset** to its default. For an ACP agent, a row of chips
    holds its other options, such as *Fast mode*, and **All options** lists
    them all. **Edit model providers** opens Settings › Providers.
  - The **mode** picker lists the five
    [permission modes](../concepts/permissions.md#modes-and-approvals) with
    what each does: **Reviewer decides, ask me** (`auto-approve`),
    **Reviewer decides, else reject** (`auto-approve-n`), **Reviewer
    decides, else allow** (`auto-approve-y`), **Always ask** (`ask`), and
    **Allow everything** (`yolo`).
- **Approvals** waiting, when there are any.
- **Where the session works**, its workspaces under their runtimes' homes;
  click for **Runtimes**.

## Assets

When an agent shows you files with `<attach …/>` tags
([Assets and attachments](../sessions/assets.md)), each tag is a card where
it is in the reply, and tags next to each other share a row. Images, video,
pages, and documents make a gallery of cards.

- **Images, SVG, and video** open the media viewer, which steps through the
  gallery. Large images and videos show a thumbnail until opened.
- **An HTML page** is a card with a live thumbnail; a click opens it in the
  side panel.
- **A Markdown document** shows its first lines; a click opens it rendered
  in the side panel.
- **Audio** is a card with a player.
- **Any other file** is a chip with its type, name, size, and a download
  button.
- **A file waiting for you** (the agent's `read` rule asks) has *Allow* and
  *Deny*; **a failed one** says why.

A file's card has *Save as asset* (in this session or the project) and
*Copy handle*, to give the asset back to an agent.

**The side panel** opens beside the chat on a desktop, and over it on a
narrower window, with *Preview* and *Source*, *Copy handle*, *Full screen*,
*Download*, and *Close*. Drag the divider to resize it. An HTML page runs
there in a sandboxed frame: its scripts run and it reaches the network, but
it has no access to the page, its storage, the daemon's token, or the
connection.

**Handles.** A handle the agent names in its reply, such as
`asset_3f9a1c2e`, is a chip that opens the asset. When an asset is written
again its cards show the new content; when it is deleted they say so. Links
of the form `#session=<id>&asset=<handle>` and
`#session=<id>&attachment=<sha256>`, which the TUI prints, open the session
and the file.

**The Assets view** lists every project's and every session's assets,
newest first. Its filter chooses a project and a level (a session's own
assets, a project's, or both); chips by kind and a search narrow further.
Each row says where the asset lives and who saved it; open, rename,
download, or delete it.

**Share links.** Every asset card, attachment card, Assets row, and the
side panel has a share button: *Create link* with an expiry, then *Copy*,
*Change expiry…*, *New link*, and *Revoke*. The **Sharing** view lists every
live link with its expiry and views, and *Revoke all*. See
[Share links](../sessions/sharing.md).

**Share conversation**, in a session's ⋮ menu or its row's menu, lists the
session's [guest links](../sessions/sharing.md#sharing-a-conversation), each
with *Copy*, *Can send*, *Change expiry…*, and *Revoke*, and makes new ones.
The guest's page is this one, with no sidebar and the session's setup
disabled.

## Managing the daemon

### Runtimes

**Runtimes** in a session's ⋮ menu (a tab of the session panel) lists the
session's attached runtimes with their status. **Attach a runtime** searches
every runtime's capabilities and asks for a workspace when one is needed,
**Detach** removes one (the daemon refuses while the session runs), and
**Retry** restarts a failed instance. While a new session is composed, it
points at the [cards](#new-session).

- Under each runtime are the MCP servers its instance uses, each with its
  state (`connected`, `connecting`, `needs_auth`, `failed`, …), tool count,
  and why it failed or what it waits for; a server shared across
  workspaces is marked `runtime-wide`.
- **Tools.** Each runtime has a **Tools** row of its
  [tool groups](../sessions/index.md#tool-groups-and-skills) as chips
  (`global`'s holds the daemon's own groups and top-level MCP servers),
  showing whether each is on, deferred, or off, and a dot saying whether
  this session, its project, or the agent set it. Click one for **On**,
  **Deferred**, **Off**, and **Reset**, with its tools and token estimate.
  The tab's count is the groups that are off.

### Machines

The **Machines** view shows each machine as a card: its operating system,
name, runtimes, and memories, with buttons to rename it, merge it into
another (its memories move too), or forget it. Under it are its runtimes,
each with how it came to the daemon (built in, started from a template, or
dialled in), whether it is connected or pinned, its platform, its
capabilities, its MCP servers with their state and tools (those
`include_tools` or `exclude_tools` leave out struck through), the ACP agents
it offers, and why it last failed to connect. Changes are written to the
runtime's `[runtimes.<id>]` table in the daemon's `config.toml`, and a
connected runtime takes them at once; a runtime that is not connected says
they apply when it connects.

- **MCP servers.** **MCP server** adds one to the runtime; each has
  **Edit**, **Enable** or **Disable**, and **Remove**. Selecting a tool
  under **Tools** leaves it out or takes it back.
- **ACP agents.** **ACP agent** declares one on the runtime (its ID, its
  command as a JSON array, its environment, description, whether it is
  enabled, and whether it
  [searches its own tools](../extend/acp-agents.md#tools-on-demand)). Each
  declaration says whether a session that attaches the runtime can run it
  now, with **Edit**, **Enable** or **Disable**, **New template** (a
  document over it), and **Remove**, which keeps its documents.
- **Connect** and **Disconnect.** A runtime started from a template has
  **Connect** while it is not connected, which starts it now to try it, and
  **Disconnect** while it is, which stops it until a session, run, or
  delegation needs it again. Disconnect is disabled while a run or
  background call uses the runtime.
- **Offline runtimes.** A runtime that connected before and is offline now
  stays on its machine, with when it was last seen and **Forget** (see
  [Offline runtimes](../concepts/machines.md#offline-runtimes)). Runtimes
  that have never connected sit under **On no machine yet**.
- **Moving a runtime.** Drag it onto another machine's card to pin it to
  that machine (on a touch screen, hold the row until it lifts). A row's
  **⋯** menu has **Move to…**, which can also create a machine, and
  **Unpin**, which lets the runtime follow the machine it reports again.
- **Add a runtime** offers three ways:
  - **Start one over ssh:** a runtime ID, the ssh host, and optionally the
    one directory its workspaces must be under. The page shows the
    `[runtimes.<id>]` template (as in
    [the ssh example](../runtimes/templates.md#example-a-repository-on-another-machine-over-ssh))
    and **Add to config.toml** writes it. The daemon starts the runtime
    only after a restart, and says so.
  - **Let one dial in:** the `cookie runtime serve --daemon` command to run
    on the other machine (see [Runtimes that dial in](../runtimes/dial-in.md)),
    with **Copy**. The command carries the daemon's runtime token, never
    the token this page connected with; it shows as dots until **Show
    token**.
  - **Guides:** links to the runtimes, ssh, dial-in, remote access, and
    service guides.

### Agents

The **Agents** view lists the agent documents beside the one open: **Your
agents** (the official agents you run), the **ACP agents**, the
**templates**, your own documents by preset, and, folded under **Built-in
helpers**, the internal agents cookie runs for itself. Each row says where
its document comes from (`customized`, `replaced`, `follows _acp`), whether
it is off or **not applied** (an edit was refused), why it cannot run when
the daemon says so, and its actions:

- **Customize** writes a document of yours that inherits the official one
  (or the `_acp` template), with the inherited keys as comments, and opens
  it; **Open** opens yours.
- **Turn off** and **Turn on**.
- **Reset** deletes your document, and **Replace** copies the official
  document whole, so refreshes no longer change it; both ask once more.

See [Inheriting an agent](../extend/agents.md#inheriting-an-agent).

An agent opens on **Resolved**: its document after every `inherit:` and
`{{default_prompt}}`, read-only. Above it, the documents it inherits are
pills you can open. Each key is marked with the document it came from and
what it replaced; **Mark where each key comes from** turns that off. Model
variables are followed by what they resolve to. A document of yours also
has **Form** and **File**, and **Apply** saves it; **Delete** is behind a
confirmation. **New agent** asks for the document's path
(`agents/<id>.md`, or `agents/<preset>/<id>.md`), and ↻ reloads the
documents from disk after editing them by hand.

Below the documents, **ACP agents on every runtime** lists the
`[acp.agents]` declarations every runtime but `global` offers (see
[ACP agents](../extend/acp-agents.md#on-every-runtime)), edited as a
runtime's own are; the Machines view's **Turn off here** leaves one off on
one runtime.

### Skills

The **Skills** view lists the skills every session can use: yours
(`~/.cookie-agent/skills/`), then the official ones, each with how to run it
(`/greet <name>`), what it does, its version, where it lives, and whether
another skill overrides it, it is for the agent only, it is hidden from the
model, or its permission asks or denies. With a session open, **This
session's** lists that session's skills, its workspace's included.
**Update official skills** refreshes the official ones now and says what
changed. See [Skills](../extend/skills.md).

### MCP servers

The **MCP** view lists every runtime's servers with their state, tools, and
last error. The global runtime's servers can be added, edited, enabled or
disabled, and removed, and are kept in your `config.toml`; a coding
runtime's come from its template. The form takes the tool filters as
comma-separated patterns (see
[choosing a server's tools](../extend/mcp.md#choosing-a-servers-tools)).
**Reconnect** works for any server, and reads **Connect** on one that is not
running yet. A server that needs authorization offers **Sign in** (see
[Signing in to MCP servers](#signing-in-to-mcp-servers)).

### Memory

The **Memory** view lists the memories by layer, grouped by machine and
project, with the files that are not valid memories. Open one to edit it,
create one at a URL (clicking a layer, group, or a project's **+** fills in
its prefix), or delete one. A memory that changed since you opened it is
never overwritten silently: you choose to reload it, overwrite it, or drop
your edit. A project's trash deletes the project, as its header's trash in
the session list does. An agent's memory (`agent://<agent>`) opens as its
parts: the description and the first keywords belong to the daemon and are
locked; the other keywords and the memory itself are yours. See
[Memory](../sessions/memory.md).

### Settings

- **Providers** lists the catalog's providers. Pick one to connect it, or to
  update or disconnect its stored connection; a connected one lists its
  models. Credentials are typed into password fields, sent once, and never
  kept by the page.
- **Configuration** shows `config.toml` as a form: each setting with its key
  and a control, in sections. An unset field shows its default, and ↺
  removes a key to go back to it. Edits wait in a bar at the foot for
  **Apply** or **Discard**; Apply writes only those keys, so the file's
  comments stay. An edit the daemon refuses, or a file that changed
  meanwhile, stays to be applied again. **Voice input** lists the
  [transcription backends](../engine/server.md#speech) in the order they are
  tried. Tables with a panel of their own (providers, MCP servers, plugins,
  runtime templates, and ACP agents) are only counted and linked, and a key
  the form has no control for shows read-only. Credentials are masked.
  **Edit the file** opens the whole file to edit and apply. **Reload from
  disk** applies edits made by hand, and **Restart daemon** applies what
  only a restart does.
- **Plugins** lists each plugin with its state, tools, hooks, and why it
  last failed, and restarts one. A plugin with
  [pages](../extend/plugins.md#pages) has **Open**, which shows them in a
  frame of the page, and **Open in new tab**; one with a settings form has
  **Settings**, marked while a required value is missing.
- **Notifications** turns push notifications on in this browser and lists
  every device the daemon pushes to; see [Notifications](#notifications).
- **Display** picks how the transcript shows agent work (**Reduced** or
  **Full**, see [Agent work](#agent-work)), which diagnostics it shows, and
  what dictation does.
- **This browser** installs the page as an app and forgets the daemon.
- **About** shows this page's and the daemon's versions and client
  protocols, the daemon's address, links to cookie's website,
  documentation, and repository, cookie's license, the third-party notices,
  and the [credits](#credits).

### Updating cookie

When the daemon finds a newer stable release or nightly on its channel,
**Update to…** appears at the foot of the sidebar. **×** hides the offer
in this browser until the next stable version or, on nightly, for seven
days. **Settings › About** still shows it.

Open the offer to see what's new. **Update** downloads and checks the
release on the daemon's machine and replaces its executable. Running
sessions continue. Choose when to [restart](#restarting-the-daemon) to
use it. If the update fails, the dialog shows the reason. Choose **Try again**
or copy the command to run on that machine. See [Update checks](../engine/server.md#update)
to turn the checks off. Source builds never check, and guests see no offer.

### Restarting the daemon

While the daemon's configuration lists parts that only a restart applies, a
banner across the top says so, such as *Restart needed to apply: plugins,
runtimes*, with **Restart daemon**. That button, the one in the connection
panel, and the one in Settings › Configuration ask first: **Restart when
idle** (the default) or **Restart now**, which names how many running turns
it interrupts. The banner then says what the restart waits for, and once
the connection closes the page reconnects on its own. See
[Restarting the daemon](../daemon/persistent.md#restarting-the-daemon) for
what each choice waits for.

## Files

**Files** in the sidebar browses the files of every connected machine, read
live through its runtime. A chip at the top picks the machine (or, for a
machine whose runtimes see different files, the runtime); on the left are
its home, `/`, and the folders opened there lately. The path bar is
breadcrumbs: click its empty space, or press `Ctrl+L`, to type or paste a
path. The filter keeps names that contain what you type, the eye shows
names starting with `.`, and the column headers sort. A folder opens on
click; a file shows on the right in the viewer of its kind: pictures, video
and audio, PDFs, HTML pages in the sandbox, Markdown, and text and code,
highlighted. Its header opens it in a new tab, downloads it, mentions its
path in the composer, saves it as an asset of the open session, or copies
its path. The address keeps the place and folder, so Back and a reload
return to them.

A session's **Files** tab does the same on the session's workspaces. The
path a read, write, or edit names in a tool row, and an attachment's *Show
in folder*, open it there.

Files can be changed too:

- **Select** with a row's checkbox, `Ctrl`/`Cmd`-click, `Shift`-click, or
  `Ctrl+A`; a bar under the path offers Copy, Cut, Download, Rename, and
  Delete. A right-click on a row, or its ⋮, offers the same and more.
- **New** (`+`) makes a folder or an empty text file, or uploads files or a
  folder.
- **Rename** (`F2`) edits the name in its row.
- **Delete** (`Delete`) asks once and removes it for good: nothing goes to a
  trash.
- **Copy, cut, and paste** (`Ctrl+C`, `Ctrl+X`, `Ctrl+V`) use the page's own
  clipboard. A paste may go to another machine; a cut removes each item
  from its source only once its copy is complete and checked.
- **Drag** rows onto a folder to move them, or copy with `Ctrl`; between
  machines a drag copies. **Drop** files from the computer to upload them.
- **Edit** a text file with the pencil in its preview, or `E`: an editor
  with search and replace. **Save** (`Ctrl+S`) writes the file only if it
  is still the one that was opened; otherwise it offers *Reload*,
  *Compare*, and *Overwrite*. Line endings and the last newline stay as the
  file has them.
- **Operations** run in the daemon and keep going when the page closes,
  except uploads; the tray in the bottom corner shows each with its
  progress and Cancel. An item whose name is taken asks: Replace (Merge for
  a folder), Keep both, or Skip.

## Schedules

**Schedules** in the sidebar opens the daemon's
[cron jobs](../sessions/scheduling.md). The list updates when any client or
agent changes a job.

- **The list.** Each job shows its name (or the start of its prompt), its
  state, its schedule with a plain reading (`0 9 * * 1-5 · every Monday to
  Friday at 09:00`), the next fire in this browser's time, its target, and
  how its last fire went. A banner says when the daemon's firing is off.
- **A job.** Click one for its details, its prompt, its history (each fire
  with **Open session**), and **Edit**, **Disable** or **Enable**, **Run
  now**, and **Delete**, behind a confirmation.
- **The form.** **New** in the view, or **Schedule a prompt** in the ⋮ menu
  (for the open session), opens it with the job's fields: **Name**,
  **Prompt**, **Schedule** (read back as you type), **Runs**, **Target**
  (the open session or **A new session each run**) and its **Delivery**,
  and for a new-session job its **Agent**, **Model** (the agent's own
  models, `default_model`, `small_model`, `utility_model`, or a model key;
  an ACP agent's own models for an ACP agent), the model's effort **level**
  by name, **Permission mode**, **Project**, **Thread key** and **Thread prompt**, and **Session title**.
  [A job](../sessions/scheduling.md#a-job) says what each does. The daemon
  checks the job when it is saved and says what it refused under the form.

## Webhooks

**Webhooks** in the sidebar opens the daemon's
[webhooks](../sessions/webhooks.md). The list updates when any client or
agent changes one.

- **The list.** Each webhook is a row: its check, its name, where its
  events go in words (`→ new sessions · primary · small_model · medium ·
  one per issue.number`),
  and how it is doing, with its last event and its last refused request.
  Then its switch and a ⋯ with **Edit**, **Send a test event**, **New
  URL…**, **New secret…**, and **Delete…**. A note says when the URLs work
  only where the page can be reached, with a link to set
  [`[public] url`](../engine/server.md#public).
- **A webhook's page.** Click a row to open it. Its head has **Send a test
  event** and **Copy URL**, and three tabs:
  - **Setup**: the **URL** and the **Secret** (masked; **Show** and
    **Copy**), what to do at the sender, and what happens to each event.
  - **Events**: counters of the requests delivered, rejected, filtered, and
    rate-limited, then each event, newest first. Click one for its request:
    the method, path, headers, and body.
  - **Rules & limits**: everything the webhook is set to, with **Edit**.

  A new webhook's page opens on a card with its URL and secret to copy and
  what to do at the sender, until **Done**.
- **The form.** **New webhook** in the view, or **Add a webhook** in the ⋮
  menu (for the open session), opens it. A new webhook **Starts from**
  **GitHub**, **Standard Webhooks**, **Bearer token**, or **Anything** (no
  check), which only fills in fields. Then: **Name and target** (the open
  session or new sessions, with their agent, model and effort level, mode, project, **One
  session per**, and **Session title**); **What the agent is told** (the
  thread prompt and the prompt); **Who may send it** (the check and its
  secret); **Which requests count** (the filter; **Edit as text** shows it
  as `cookie webhook --filter` lines); and **Advanced** (delivery, headers
  the agent sees, and limits). [A webhook](../sessions/webhooks.md#a-webhook)
  says what each does.
- **In a transcript**, a [thread prompt](../sessions/webhooks.md) shows
  `from webhook <name>` (or `from cron job <name>`) above its message.

## Forwards

**Forwards** in the sidebar opens the daemon's
[forwards](../sessions/forwards.md). Each row shows its title (or route),
kind, status, connections and bytes, and when it ends, with **Open** for a
web app. A click opens its page: **Overview** (its address with **Copy
address**, traffic, who made it, a new expiry, a web forward's **Share
links**, and **Delete…**) and **Connections** (its latest connections).
**New forward** opens a form: the kind (HTTP, TCP, or UDP), the machine,
host, and port the connections go to, for TCP and UDP where it listens, a
title, and when it ends.

## Usage

**Usage** in the sidebar shows cost, tokens, and cache hit rates across the
daemon's sessions, by agent, model, or provider; see
[the workspace dashboard](../sessions/usage.md#workspace-dashboard). A
session's own usage is its session panel's **Usage** tab.

## Phones

The page works from 360 px wide, in portrait and landscape.

- **Chat.** The title bar has the sidebar button, the title, and ⋮; a
  subagent's session has **‹** before its title, which goes to its parent.
  The bottom bar sits above the composer, and one chip there opens one
  sheet with the agent, the model, and the permission mode. Every picker
  and sheet opens from the bottom.
- **Sheets.** A sheet has a grip at its top: drag it down, or flick it, to
  close the sheet; drag it up, or tap it, for the full height.
- **Two levels.** Each view has a first level, its list, and a second, the
  item open in it, each filling the screen; the sidebar button goes back up
  to the list.
- **The sidebar.** The page opens on it. A tab bar at its foot has
  **Chats**, **Files**, and **More** (the other views, Settings, the
  connection, and the theme). Back, the sidebar button, or choosing a
  session or view hides it. A long press on a session's row lays out the
  row's actions under it, and one on a project's header shows its **⋯**.
- **Back** steps out of the innermost thing open: a sheet, an item, the
  sidebar, then a view other than Chat. Only Back from the conversation,
  with nothing open, leaves the installed app.
- **On its side** a phone gets the tablet layout.
- **The on-screen keyboard.** The page sizes itself to what the keyboard
  leaves visible, and the bottom bar steps aside while the composer has
  focus.
- **Reaching the daemon** from a phone takes one of the ways in
  [Forwarding and tunnels](../daemon/remote-access.md#forwarding-and-tunnels).
  Without TLS the token crosses the network in the clear.

## Installing as an app

The page installs to a phone's home screen, or as a desktop app, and then
opens in its own window without the browser's address bar. It keeps its own
files on the device, so it opens without a network, or while the daemon does
not answer, and connects by itself once the daemon is back. It also keeps
[recent sessions](#sessions-kept-on-the-device), so the session list and the
session you had open show at once, to read, while the page reconnects. A
page that has none of them yet (the first launch of a daemon, or after
**Forget**) says it is waiting for the daemon, with **Retry now** and
**Change** (to enter another URL or token).

With a network, the page always matches the daemon's own build: a page
opened from its kept files that finds the daemon on another build updates
itself and reloads once.

**It needs HTTPS.** A browser installs only a page from a secure origin:
HTTPS, or `localhost` and `127.0.0.1` on the daemon's own machine. A page
opened over plain HTTP on a LAN or Tailscale address cannot be installed,
and Settings › This browser says so. The easy way to HTTPS is
[Tailscale Serve](https://tailscale.com/kb/1312/serve) on the daemon's
machine, with the daemon on its default loopback address:

```sh
tailscale serve --bg 7419   # https://<host>.<tailnet>.ts.net/ → 127.0.0.1:7419
```

Open the page on the phone with
`cookie web --url wss://<host>.<tailnet>.ts.net/ws`'s link.

Tailscale Serve needs HTTPS certificates turned on for the tailnet (MagicDNS
and HTTPS in its admin console). `tailscale serve reset` turns it off again
(see [Remote access](../daemon/remote-access.md#forwarding-and-tunnels)).

Where the browser can install the page, the page offers it:

- **Android (Chrome and other Chromium browsers) and desktop Chrome or
  Edge.** **Install app** opens the browser's install prompt. It is in
  Settings › This browser and under the connect screen, and on a phone a
  banner offers it once. Where the browser has no prompt (Firefox, or
  Chrome before the page has been used for a moment), Settings › This
  browser points to the browser's own menu.
- **iPhone and iPad.** Tap **Share** in the browser's toolbar, then **Add
  to Home Screen**. The app iOS adds keeps its own storage, so the first
  time it opens it asks for the token: paste the link `cookie web` prints
  into its Token field.

The app opens at the page's own address and connects with the token the
browser stored. Uninstall it as you would any web app. The browser keeps
the token, the page's settings, the sessions it kept, and the page's files
in site storage afterwards: **Forget this daemon** deletes the token and
the kept sessions, and clearing the site's data removes the rest.

### Sessions kept on the device

The page keeps, for each daemon it connects to, the session list and the
newest part of the sessions of the 8 trees (a session and its subagents) you
viewed most recently, in the browser's IndexedDB. A launch shows them while
it connects: with a phone's page closed in the background, or with the
daemon not answering, the list and the session you had open (or the one a
notification opened) are there to read, with the same "Reconnecting" pill as
a dropped connection. Nothing can be sent until the connection is back. A
session you open that has no kept copy loads as usual, or waits for the
connection.

Once connected, a kept session reads only what came after its copy; if
that is more than a window of events, it reads its newest window again. Older
history you scrolled back to, whole tool results, files, and the reply that
was streaming when the page closed are not kept. A session whose kept copy
passes 2 MiB, or a daemon whose copies pass 32 MiB, loses the copy (the least
recently viewed trees first), and a session that is deleted or archived
loses it at once.

**What is kept is not encrypted.** It is stored as the daemon sent it, in the
page's site storage, beside the token: anyone who can open the unlocked
device's browser data can read those sessions, including the commands they
ran and the file contents they read. **Forget this daemon** deletes it, as
does clearing the site's data. A browser that cannot keep it (some private
windows) keeps nothing. A conversation share's guest page keeps nothing.
If another daemon starts answering at the same address, the page deletes what
it kept of the old one before showing any of it.

## Notifications

The daemon can notify your phone, or any browser, when a session needs you,
even while the page is closed: a root session's run ended and nothing will
start another without you, an approval, question, or blocked goal waits for
you anywhere in its tree, or the daemon restarts. Nothing is pushed for a
session a client shows you at that moment. See
[Push Notifications](../engine/server.md#notifications) for exactly when each is
sent and what `[notifications]` changes.

**Turning them on.** Open Settings › Notifications and choose **Turn on
notifications**; the browser asks whether to allow them.

- **It needs HTTPS**, as installing does (see
  [Installing as an app](#installing-as-an-app)).
- **iPhone and iPad** (iOS and iPadOS 16.4 or later) notify only the
  installed app: add the page to the Home Screen first, open it from there,
  and turn notifications on in the app.
- **Android** notifies Chrome and other browsers through Google's push
  service, so a phone without Google Play services may not receive them.
- **Blocked.** If you blocked notifications for the page, allow them again
  in the browser's site settings.

Once on, **Send test** sends one at once, and **Turn off** stops them.
**Devices** lists every browser the daemon pushes to, with when it last sent
one and why the last one failed; **Remove** stops another device's. On a
desktop or Android, uninstalling the app may leave the browser's own
subscription in place, so turn notifications off first. A browser takes
notifications from one daemon at a time: on a page connected to another
daemon since, Settings offers **Switch to this daemon**.

**Clicking one** opens its session on the daemon it came from; an approval
or a question opens ready to answer.

**The news is already there.** When a notification arrives, the app's
service worker also asks the daemon for what is new in that session, with a
ticket in the push that opens only that session's transcript for as long as
the push can arrive,
and keeps the answer in the browser. Opening the session shows the turn the
notification announced at once, even with the phone offline or the daemon not
answering. It is the same copy [recent sessions](#installing-as-an-app) are
kept in, unencrypted on the device; if the worker cannot reach the daemon,
the session simply reads as it does without this.

**What leaves the machine.** Each notification goes, encrypted for the
browser, through the browser's push service (Google, Apple, or Mozilla),
which sees only its size and time. The daemon needs outbound HTTPS; nothing
has to reach it from the internet, and no account is needed.

## Signing in to MCP servers

A remote MCP server that wants OAuth shows `needs_auth` in the MCP view,
with **Sign in**. Servers connect only when a session uses them
([connection lifecycle](../extend/mcp.md#connection-lifecycle)), so until
then a server shows **Connect**, and one that wants OAuth asks for the
sign-in once it connects. Only the daemon's own (global) servers can sign
in here.

- **Sign in** opens the authorization page in a new tab. The tab the
  authorization server sends back hands the result to the tab that started
  the sign-in and closes, and that tab says "Signed in to `<server>`" or
  what went wrong.
- **Paste the address you landed on.** While a sign-in waits, the MCP view
  has a field for the address the browser ended on, for a sign-in that
  ends where the page cannot continue: on an iPhone, Safari cannot finish a
  sign-in the home-screen app started, so it shows the address with **Copy
  the address** to paste into the app.
- **HTTPS.** Most authorization servers send the browser back only to an
  `https` address or to this machine's loopback; on a plain `http` page at
  another address, the MCP view warns.

The page is its own redirect (its address with `?oauth=callback`). See
[Signing in from the web client](../extend/mcp.md#signing-in-from-the-web-client)
for redirects and a configured `client_id`.

## Asking for a star

Once the daemon has been used for 7 days, the page asks once whether you
would star Cookie Agent on GitHub. **Star as @login** stars it with the
GitHub token on the daemon's machine (`GH_TOKEN`, `GITHUB_TOKEN`, or a `gh`
signed in), else **Star on GitHub** opens the repository. **Later** hides
the card for 7 days, and **Don't remind me** for good. The daemon keeps the
answer in `~/.cookie-agent/star.json` and never keeps the token.

## Credits

Settings › About lists the licences of what the page is built from: the
[Lucide](https://lucide.dev) icons (ISC) and
[Font Awesome Free](https://fontawesome.com) brand logos (CC BY 4.0), the
brand marks of agents, model makers, and providers from
[Lobe Icons](https://github.com/lobehub/lobe-icons) (MIT; the marks belong to
their owners), the Inter and JetBrains Mono fonts (SIL Open Font License 1.1), and highlight.js
(BSD 3-Clause), with cookie's license and `THIRD-PARTY-NOTICES.txt`.

## Hosting the page elsewhere

Every release attaches the page as `cookie-agent-web.tar.gz`. Its files use
relative paths, so any static host can serve them from any path. The page
then fills in a URL on that host, which you edit to name the daemon. A page
newer than its daemon hides what the daemon does not offer.

## Building the page

A `cookie` built from a fresh checkout serves a placeholder page; see
[Web client and browser suites](../development/building.md#web-client-and-browser-suites)
to build the real one.
